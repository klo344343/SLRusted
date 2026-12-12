//! `BadgeToken`: the Central Server's signed badge and staff permissions token.
//!
//! This is the isolated parser and model only: nothing here contacts the Central Server.
//! The authentication path verifies the token's signature, serial, user id hash and
//! nickname against the authentication token exactly as
//! `PlayerAuthenticationManager.ProcessAuthenticationResponse` does; applying the staff
//! flags to `ServerRoles` is a separate, later step (see docs/central-server-gaps.md).

use chrono::{DateTime, FixedOffset};
use serde::Deserialize;
use sha2::{Digest, Sha512};

use crate::token::{Token, TokenError};

/// `BadgeToken` (JSON field names as in the game).
#[derive(Clone, Debug, PartialEq, Deserialize, serde::Serialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct BadgeToken {
    pub badge_text: Option<String>,
    pub badge_color: Option<String>,
    /// `BadgeType`: 0 patreon, 1 staff, 2 management, 3 hidden-by-default.
    pub badge_type: i32,
    pub staff: bool,
    pub remote_admin: bool,
    pub management: bool,
    pub overwatch_mode: bool,
    pub global_banning: bool,
    pub ra_permissions: u64,
    pub user_id: String,
    /// Base64 (UTF-8) nickname.
    pub nickname: String,
    pub issuance_time: DateTime<FixedOffset>,
    pub expiration_time: DateTime<FixedOffset>,
    pub usage: String,
    pub issued_by: String,
    pub serial: String,
    pub test_signature: bool,
    pub token_version: i32,
}

impl Default for BadgeToken {
    fn default() -> Self {
        let epoch = DateTime::<chrono::Utc>::UNIX_EPOCH.fixed_offset();
        Self {
            badge_text: None,
            badge_color: None,
            badge_type: 0,
            staff: false,
            remote_admin: false,
            management: false,
            overwatch_mode: false,
            global_banning: false,
            ra_permissions: 0,
            user_id: String::new(),
            nickname: String::new(),
            issuance_time: epoch,
            expiration_time: epoch,
            usage: String::new(),
            issued_by: String::new(),
            serial: String::new(),
            test_signature: false,
            token_version: 0,
        }
    }
}

impl Token for BadgeToken {
    fn user_id(&self) -> &str {
        &self.user_id
    }
    fn usage(&self) -> &str {
        &self.usage
    }
    fn issuance_time(&self) -> DateTime<FixedOffset> {
        self.issuance_time
    }
    fn expiration_time(&self) -> DateTime<FixedOffset> {
        self.expiration_time
    }
    fn test_signature(&self) -> bool {
        self.test_signature
    }
    fn token_version(&self) -> i32 {
        self.token_version
    }
}

/// Why a verified badge token was rejected (`RejectBadgeToken` / `RejectAuthentication`
/// reasons).
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum BadgeError {
    #[error("token serial number mismatch.")]
    Serial,
    #[error("badge token UserID mismatch.")]
    UserId,
    #[error("badge token nickname mismatch.")]
    Nickname,
}

impl BadgeToken {
    /// The checks after `TryGetToken<BadgeToken>("Badge request")`:
    /// the serial equals the authentication token's, the user id is the upper-case hex
    /// SHA-512 of the salted user id, and the nickname equals the player's.
    pub fn check_against_auth(
        &self,
        auth_serial: &str,
        salted_user_id: &str,
        nickname: &str,
    ) -> Result<(), BadgeError> {
        if self.serial != auth_serial {
            return Err(BadgeError::Serial);
        }
        let hashed: String = Sha512::digest(salted_user_id.as_bytes())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
        if self.user_id != hashed {
            return Err(BadgeError::UserId);
        }
        if crate::token::base64_utf8(&self.nickname).as_deref() != Some(nickname) {
            return Err(BadgeError::Nickname);
        }
        Ok(())
    }

    /// Whether the token carries a badge at all (`BadgeText`/`BadgeColor` not "(none)").
    pub fn has_badge(&self) -> bool {
        self.badge_text.as_deref().is_some_and(|s| s != "(none)")
            || self.badge_color.as_deref().is_some_and(|s| s != "(none)")
    }
}

/// `ServerRoles.GlobalPerms` bits the badge token grants (the constants of
/// `ProcessAuthenticationResponse`, verified against 14.2.9):
/// - management/global banning on a verified server: `0x800000 | 0x100000`;
/// - overwatch mode: `0x1000`;
/// - any staff/management/global banning flag: `0x1020000`;
/// - the token's `RaPermissions` (or full permissions when 0 and northwood access is on)
///   when the matching access switch allows it.
pub fn global_perms(
    token: &BadgeToken,
    verified: bool,
    access: StaffAccess,
    full_perm: u64,
) -> u64 {
    let mut perms = 0u64;
    let ra = if token.ra_permissions == 0 || access.northwood {
        full_perm
    } else {
        token.ra_permissions
    };
    if (token.management || token.global_banning) && verified {
        perms |= 0x80_0000 | 0x10_0000;
    }
    if token.overwatch_mode {
        perms |= 0x1000;
    }
    if token.staff || token.management || token.global_banning {
        perms |= 0x102_0000;
    }
    if (token.staff && access.northwood)
        || (token.remote_admin && access.staff)
        || (token.management && access.managers)
        || (token.global_banning && access.banning_team)
    {
        perms |= ra;
    }
    perms
}

/// The `enable_*_access` switches of `config_remoteadmin.txt` that gate the token's flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StaffAccess {
    /// `enable_northwood_access` (a test-server switch; false by default).
    pub northwood: bool,
    /// `enable_staff_access`.
    pub staff: bool,
    /// `enable_manager_access`.
    pub managers: bool,
    /// `enable_banteam_access`.
    pub banning_team: bool,
}

/// `SignedToken::verify` for a badge token ("Badge request" usage).
pub fn verify_badge_token(
    signed: &crate::token::SignedToken,
    key: &sl_crypto::PublicKey,
    now: DateTime<chrono::Utc>,
    test_server: bool,
) -> Result<BadgeToken, TokenError> {
    signed.verify("Badge request", key, now, test_server)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use sl_crypto::SigningKey;

    fn salted_id_hash(id: &str) -> String {
        Sha512::digest(id.as_bytes())
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect()
    }

    fn token() -> BadgeToken {
        BadgeToken {
            badge_text: Some("Northwood Staff".into()),
            badge_color: Some("red".into()),
            badge_type: 1,
            staff: true,
            serial: "serial-1".into(),
            user_id: salted_id_hash("76561198000000000@steam$salt"),
            nickname: base64::engine::general_purpose::STANDARD.encode("Nick"),
            usage: "Badge request".into(),
            token_version: 2,
            expiration_time: chrono::Utc::now().fixed_offset() + chrono::Duration::hours(1),
            issuance_time: chrono::Utc::now().fixed_offset(),
            ..Default::default()
        }
    }

    #[test]
    fn checks_match_the_authentication_token() {
        let t = token();
        assert_eq!(
            t.check_against_auth("serial-1", "76561198000000000@steam$salt", "Nick"),
            Ok(())
        );
        assert_eq!(
            t.check_against_auth("other", "76561198000000000@steam$salt", "Nick"),
            Err(BadgeError::Serial)
        );
        assert_eq!(
            t.check_against_auth("serial-1", "someone@steam", "Nick"),
            Err(BadgeError::UserId)
        );
        assert_eq!(
            t.check_against_auth("serial-1", "76561198000000000@steam$salt", "Other"),
            Err(BadgeError::Nickname)
        );
        let mut malformed = t;
        malformed.nickname = "%%%".into();
        assert_eq!(
            malformed.check_against_auth("serial-1", "76561198000000000@steam$salt", ""),
            Err(BadgeError::Nickname)
        );
    }

    #[test]
    fn signature_verification_uses_the_badge_usage() {
        let master = SigningKey::generate();
        let t = token();
        let json = serde_json::to_string(&t).unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&json);
        let sig = base64::engine::general_purpose::STANDARD.encode(master.sign(&b64));
        let signed = crate::token::SignedToken {
            token: b64,
            signature: sig,
        };
        let verified =
            verify_badge_token(&signed, &master.public_key(), chrono::Utc::now(), false).unwrap();
        assert_eq!(verified, t);
        // The authentication usage is refused for a badge token.
        let mut wrong = t.clone();
        wrong.usage = "Authentication".into();
        let json = serde_json::to_string(&wrong).unwrap();
        let b64 = base64::engine::general_purpose::STANDARD.encode(&json);
        let sig = base64::engine::general_purpose::STANDARD.encode(master.sign(&b64));
        let signed = crate::token::SignedToken {
            token: b64,
            signature: sig,
        };
        assert!(matches!(
            verify_badge_token(&signed, &master.public_key(), chrono::Utc::now(), false),
            Err(TokenError::Usage { .. })
        ));
    }

    #[test]
    fn global_perms_follow_the_access_switches() {
        let full = 0xFFFF_FFFF_FFFF_FFFFu64;
        let mut t = token();
        t.ra_permissions = 0x100;
        // Staff without any access switch: only the staff marker bits.
        assert_eq!(
            global_perms(&t, false, StaffAccess::default(), full),
            0x102_0000
        );
        // enable_staff_access gates the token's RemoteAdmin flag (not Staff).
        t.remote_admin = true;
        let access = StaffAccess {
            staff: true,
            ..Default::default()
        };
        assert_eq!(global_perms(&t, false, access, full), 0x102_0000 | 0x100);
        // RaPermissions 0 with northwood access means full permissions.
        t.ra_permissions = 0;
        let access = StaffAccess {
            northwood: true,
            ..Default::default()
        };
        assert_eq!(global_perms(&t, false, access, full), 0x102_0000 | full);
        // Management on a verified server adds the two verified-only bits.
        let mut m = token();
        m.staff = false;
        m.management = true;
        m.ra_permissions = 0x200;
        let access = StaffAccess {
            managers: true,
            ..Default::default()
        };
        assert_eq!(
            global_perms(&m, true, access, full),
            0x102_0000 | 0x80_0000 | 0x10_0000 | 0x200
        );
        assert_eq!(global_perms(&m, false, access, full), 0x102_0000 | 0x200);
        // Overwatch mode adds its bit regardless of access.
        let mut o = token();
        o.staff = false;
        o.overwatch_mode = true;
        assert_eq!(
            global_perms(&o, false, StaffAccess::default(), full),
            0x1000
        );
    }

    #[test]
    fn has_badge_matches_the_none_checks() {
        let mut t = token();
        assert!(t.has_badge());
        t.badge_text = Some("(none)".into());
        t.badge_color = Some("(none)".into());
        assert!(!t.has_badge());
        t.badge_color = Some("red".into());
        assert!(t.has_badge());
        t.badge_text = Some(String::new());
        t.badge_color = None;
        assert!(t.has_badge());
        t.badge_text = None;
        assert!(!t.has_badge());
        let json = serde_json::to_string(&t).unwrap();
        let decoded: BadgeToken = serde_json::from_str(&json).unwrap();
        assert!(!decoded.has_badge());
    }
}
