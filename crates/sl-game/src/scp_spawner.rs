//! Round start SCP selection: `ScpPlayerPicker` (who becomes an SCP, by tickets) and
//! `ScpSpawner` (which SCPs, by spawn chance, and who gets which, by preference).
//!
mod tickets;

use std::path::PathBuf;

use std::collections::HashMap;

use rand::Rng;
use rand::seq::SliceRandom;

use crate::roles::role::{SCP_049, SCP_079, SCP_096, SCP_106, SCP_173, SCP_939, SCP_953, SCP_3114};

/// SCP roles in `PlayerRoleLoader.AllRoles` order (by `RoleTypeId`): 173, 106, 049, 079, 096, 939, 3114, 953.
pub const SPAWNABLE_SCPS: [i8; 8] = [
    SCP_173, SCP_106, SCP_049, SCP_079, SCP_096, SCP_939, SCP_3114, SCP_953,
];

/// `ScpPlayerPicker.DefaultTickets` / `HumanTicketBonus`.
use tickets::{DEFAULT_TICKETS, Ledger};
const HUMAN_TICKET_BONUS: i64 = 2;

/// A player's `ScpSpawnPreferences.SpawnPreferences`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preferences {
    pub opt_out: bool,
    /// Role → preference, clamped to -5..=5.
    pub roles: HashMap<i8, i32>,
}

impl Preferences {
    /// `new SpawnPreferences(reader)`.
    pub fn read(payload: &[u8]) -> Option<Self> {
        let mut r = mirror_proto::NetworkReader::new(payload);
        let opt_out = r.read_bool().ok()?;
        let count = r.read_u8().ok()?;
        let mut roles = HashMap::new();
        for _ in 0..count {
            let role = r.read_i8().ok()?;
            let pref = r.read_i8().ok()? as i32;
            roles.insert(role, pref.clamp(-5, 5));
        }
        Some(Self { opt_out, roles })
    }
}

/// `ISpawnableScp.GetSpawnChance`. SCP-3114 only spawns on Halloween/Christmas
/// (`Scp3114Role.EnableSpawning`); 14.2.9 compiles ActiveHoliday=None, so it needs the
/// server's explicit holiday override.
fn spawn_chance(scp: i8, already: &[i8], active_holiday: i32) -> f32 {
    match scp {
        SCP_079 => {
            if !already.is_empty() && !already.contains(&SCP_096) {
                already.len() as f32
            } else {
                0.0
            }
        }
        SCP_096 => {
            if !already.is_empty() && !already.contains(&SCP_079) {
                1.0
            } else {
                0.0
            }
        }
        SCP_3114 => {
            if crate::seasonal::scp3114_spawns(active_holiday) {
                1.0
            } else {
                0.0
            }
        }
        // Scp953Role.GetSpawnChance in the December 12 public beta.
        SCP_953 => 2.0,
        _ => 1.0,
    }
}

/// `ISpawnableScp.AllowFallback` / `RespectPreferences`: false only for 3114 off-holiday.
fn allows_fallback(scp: i8, active_holiday: i32) -> bool {
    scp != SCP_3114 || crate::seasonal::scp3114_spawns(active_holiday)
}

/// A candidate: user id and its preferences.
pub struct Candidate<'a> {
    pub user_id: &'a str,
    pub preferences: Option<&'a Preferences>,
}

#[derive(Default)]
pub struct ScpSpawner {
    tickets: Ledger,
    ticket_warning: Option<String>,
    /// Whether the SCP-953 disguise registry and role data loaded (`Session::set_scp953`).
    /// Without them the role must never be picked: it would spawn without its abilities.
    scp953_available: bool,
}

impl ScpSpawner {
    pub fn set_scp953_available(&mut self, available: bool) {
        self.scp953_available = available;
    }

    pub fn set_tickets_file(&mut self, file: Option<PathBuf>) {
        self.tickets.set_file(file);
    }

    pub fn take_ticket_warning(&mut self) -> Option<String> {
        self.ticket_warning.take()
    }

    fn tickets(&self, c: &Candidate) -> i64 {
        if c.preferences.is_some_and(|p| p.opt_out) {
            return 0;
        }
        self.tickets.count(c.user_id)
    }

    /// `ScpSpawner.NextScp`.
    fn next_scp(&self, enqueued: &[i8], active_holiday: i32, rng: &mut impl Rng) -> i8 {
        // Without the disguise registry SCP-953 cannot be initialized; keep it out
        // of both the weighted pick and the least-frequent fallback.
        let pool: Vec<i8> = SPAWNABLE_SCPS
            .iter()
            .copied()
            .filter(|s| *s != SCP_953 || self.scp953_available)
            .collect();
        let chances: Vec<f32> = pool
            .iter()
            .map(|s| {
                if enqueued.contains(s) {
                    0.0
                } else {
                    spawn_chance(*s, enqueued, active_holiday).max(0.0)
                }
            })
            .collect();
        let total: f32 = chances.iter().sum();
        if total == 0.0 {
            // RandomLeastFrequentScp.
            let count = |s: i8| enqueued.iter().filter(|e| **e == s).count();
            let allowed: Vec<i8> = pool
                .into_iter()
                .filter(|s| allows_fallback(*s, active_holiday))
                .collect();
            let least = allowed.iter().map(|s| count(*s)).min().unwrap_or(0);
            let backups: Vec<i8> = allowed.into_iter().filter(|s| count(*s) == least).collect();
            return *backups.choose(rng).unwrap();
        }
        let mut roll = rng.gen_range(0.0..total);
        for (i, c) in chances.iter().enumerate() {
            roll -= c;
            if roll < 0.0 {
                return pool[i];
            }
        }
        *pool.last().unwrap()
    }

    /// `ScpPlayerPicker.ChoosePlayers` + `ScpSpawner.SpawnScps`: (candidate index, SCP role).
    pub fn spawn_scps(
        &mut self,
        candidates: &[Candidate],
        target: usize,
        active_holiday: i32,
        rng: &mut impl Rng,
    ) -> Vec<(usize, i8)> {
        let mut enqueued = Vec::new();
        for _ in 0..target {
            let next = self.next_scp(&enqueued, active_holiday, rng);
            enqueued.push(next);
        }
        let now = chrono::Utc::now().timestamp();
        let can_save = match self.tickets.begin(now) {
            Ok(()) => true,
            Err(err) => {
                self.ticket_warning =
                    Some(format!("SCP tickets: could not read ScpTickets.txt: {err}"));
                false
            }
        };
        let mut chosen = self.choose_players(candidates, target, now, rng);
        if can_save && let Err(err) = self.tickets.save() {
            self.ticket_warning =
                Some(format!("SCP tickets: could not save ScpTickets.txt: {err}"));
        }
        let mut result = Vec::new();
        while !enqueued.is_empty() {
            let scp = enqueued.remove(0);
            // AssignScp: weights from the preference for this SCP minus those for the others.
            let points: Vec<i32> = chosen
                .iter()
                .map(|&i| {
                    if !allows_fallback(scp, active_holiday) {
                        return 0;
                    }
                    let pref = |s: i8| {
                        candidates[i]
                            .preferences
                            .and_then(|p| p.roles.get(&s).copied())
                            .unwrap_or(0)
                    };
                    pref(scp) - enqueued.iter().map(|o| pref(*o)).sum::<i32>()
                })
                .collect();
            let floor = points.iter().copied().fold(1, i32::min);
            let weights: Vec<f32> = points
                .iter()
                .map(|p| ((p - floor + 1) as f32).powi(chosen.len() as i32))
                .collect();
            let total: f32 = weights.iter().sum();
            let roll = total * rng.r#gen::<f32>();
            let mut acc = 0.0;
            for (k, w) in weights.iter().enumerate() {
                acc += w;
                if acc >= roll {
                    result.push((chosen.remove(k), scp));
                    break;
                }
            }
        }
        result
    }

    /// `ScpPlayerPicker.ChoosePlayers`: the most tickets first, then weighted by tickets; every
    /// other candidate gains tickets, the chosen go back to the default.
    fn choose_players(
        &mut self,
        candidates: &[Candidate],
        target: usize,
        now: i64,
        rng: &mut impl Rng,
    ) -> Vec<usize> {
        let mut chosen = Vec::new();
        if target > 0 {
            let most = candidates
                .iter()
                .map(|c| self.tickets(c))
                .max()
                .unwrap_or(0);
            let top: Vec<usize> = (0..candidates.len())
                .filter(|&i| self.tickets(&candidates[i]) == most)
                .collect();
            if let Some(&pick) = top.choose(rng) {
                chosen.push(pick);
            }
            let left = target.saturating_sub(chosen.len());
            let mut pool: Vec<(usize, f64)> = (0..candidates.len())
                .filter(|i| !chosen.contains(i))
                .map(|i| (i, (self.tickets(&candidates[i]) as f64).powi(left as i32)))
                .collect();
            let mut total: f64 = pool.iter().map(|(_, w)| w).sum();
            for _ in 0..left {
                let mut roll = rng.r#gen::<f32>() as f64 * total;
                let Some(k) = pool.iter().position(|(_, w)| {
                    roll -= w;
                    roll <= 0.0
                }) else {
                    break;
                };
                let (i, w) = pool.remove(k);
                total -= w;
                chosen.push(i);
            }
        }
        for c in candidates {
            if !c.preferences.is_some_and(|p| p.opt_out) {
                let t = self.tickets(c);
                self.tickets.set(c.user_id, t + HUMAN_TICKET_BONUS, now);
            }
        }
        for &i in &chosen {
            self.tickets
                .set(candidates[i].user_id, DEFAULT_TICKETS, now);
        }
        chosen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_and_tickets() {
        let mut w = mirror_proto::NetworkWriter::new();
        w.write_bool(false)
            .write_u8(2)
            .write_i8(0)
            .write_i8(9)
            .write_i8(9)
            .write_i8(-3);
        let prefs = Preferences::read(w.as_bytes()).unwrap();
        assert_eq!(prefs.roles[&0], 5, "clamped");
        assert_eq!(prefs.roles[&9], -3);

        let mut spawner = ScpSpawner::default();
        let mut rng = rand::thread_rng();
        let candidates = [
            Candidate {
                user_id: "a",
                preferences: Some(&prefs),
            },
            Candidate {
                user_id: "b",
                preferences: None,
            },
        ];
        let picked = spawner.spawn_scps(&candidates, 1, crate::seasonal::holiday::NONE, &mut rng);
        assert_eq!(picked.len(), 1);
        let (who, scp) = picked[0];
        // A lone SCP is never 079 or 096 (they need another SCP first), nor 3114.
        assert!([0, 3, 5, 16].contains(&scp), "{scp}");
        // The other player gained tickets; the SCP went back to 10.
        let other = candidates[1 - who].user_id;
        assert_eq!(
            spawner.tickets.count(other),
            DEFAULT_TICKETS + HUMAN_TICKET_BONUS
        );
        assert_eq!(
            spawner.tickets.count(candidates[who].user_id),
            DEFAULT_TICKETS
        );
    }

    #[test]
    fn scp953_weight_is_independent_of_previous_roles() {
        for prior in [&[][..], &[SCP_079], &[SCP_173, SCP_096]] {
            assert_eq!(
                spawn_chance(SCP_953, prior, crate::seasonal::holiday::NONE),
                2.0
            );
        }
    }

    #[test]
    fn scp953_never_picked_without_disguise_data() {
        use rand::{SeedableRng, rngs::StdRng};

        let users: Vec<String> = (0..8).map(|i| format!("u{i}")).collect();
        let candidates: Vec<Candidate> = users
            .iter()
            .map(|u| Candidate {
                user_id: u,
                preferences: None,
            })
            .collect();
        let mut rng = StdRng::seed_from_u64(953);
        // Unavailable (the default): no round may pick SCP-953, weighted or fallback.
        let mut spawner = ScpSpawner::default();
        for _ in 0..200 {
            let picked =
                spawner.spawn_scps(&candidates, 3, crate::seasonal::holiday::NONE, &mut rng);
            assert!(
                picked.iter().all(|(_, s)| *s != SCP_953),
                "SCP-953 picked without disguise data: {picked:?}"
            );
        }
        let mut spawner = ScpSpawner::default();
        spawner.set_scp953_available(true);
        let mut seen = false;
        for _ in 0..200 {
            let picked =
                spawner.spawn_scps(&candidates, 3, crate::seasonal::holiday::NONE, &mut rng);
            if picked.iter().any(|(_, s)| *s == SCP_953) {
                seen = true;
            }
        }
        assert!(seen, "SCP-953 never picked with valid disguise data");
    }
}
