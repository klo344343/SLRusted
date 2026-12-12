//! The preauth challenge cap: a flood of distinct addresses cannot grow the challenge map
//! without bound, and legitimate joins still complete.

use std::net::SocketAddr;
use std::time::Duration;

use litenet::DataWriter;
use sl_auth::preauth::PreauthConfig;
use sl_auth::{Decision, Preauth, ServerView};
use sl_crypto::SigningKey;

#[derive(Default)]
struct Server;
impl ServerView for Server {
    fn query_ban(
        &self,
        _user_id: Option<&str>,
        _ip: &str,
    ) -> (
        Option<sl_auth::preauth::BanDetails>,
        Option<sl_auth::preauth::BanDetails>,
    ) {
        (None, None)
    }
    fn is_whitelisted(&self, _user_id: &str) -> bool {
        false
    }
    fn is_on_whitelist(&self, _user_id: &str) -> bool {
        false
    }
    fn has_reserved_slot(&self, _user_id: &str) -> bool {
        false
    }
    fn ban_team_slots(&self) -> bool {
        false
    }
    fn ban_team_bypass_geo(&self) -> bool {
        false
    }
    fn connected_peers(&self) -> usize {
        0
    }
    fn slots(&self) -> usize {
        20
    }
    fn reserved_slots(&self) -> usize {
        0
    }
}

/// A 15.0.0 offline request with no challenge answer (asks for a challenge).
fn request() -> Vec<u8> {
    let mut w = DataWriter::new();
    w.put_u8(0).put_u8(15).put_u8(0).put_u8(0).put_bool(false);
    w.put_i32(0);
    w.into_bytes()
}

fn addr(i: u32) -> SocketAddr {
    // Spread across many /24s so the per-IP rate limit does not mask the cap.
    format!("10.{}.{}.{}:50000", i / 65536, (i / 256) % 256, i % 256)
        .parse()
        .unwrap()
}

#[test]
fn challenge_map_is_bounded_and_cleans_up() {
    let key = SigningKey::generate();
    let config = PreauthConfig {
        online_mode: false,
        max_challenges: 32,
        // Disable the per-IP rate limit so each distinct address gets a challenge.
        ip_rate_limiting: false,
        ..PreauthConfig::default()
    };
    let mut p = Preauth::new(config, Some(key.public_key()));
    p.delay_connections = false;
    let s = Server;

    let mut issued = 0;
    for i in 0..200u32 {
        if matches!(
            p.process(addr(i), &request(), 0, 1_762_300_000, &s),
            Decision::Reject { .. }
        ) {
            issued += 1;
        }
    }
    assert!(issued <= 32, "challenge cap held, issued {issued}");

    // After the challenge window and a cleanup tick, the map is empty and new joins work.
    p.tick(
        Duration::from_secs(9),
        std::time::Instant::now() + Duration::from_secs(9),
    );
    let again = p.process(addr(1000), &request(), 0, 1_762_300_000, &s);
    assert!(
        matches!(again, Decision::Reject { .. }),
        "a fresh challenge is issued after cleanup"
    );
}
