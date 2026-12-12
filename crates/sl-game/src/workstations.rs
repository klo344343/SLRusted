//! `InventorySystem.Items.Firearms.Attachments.WorkstationController` state transitions.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    #[default]
    Offline = 0,
    PoweringUp = 1,
    PoweringDown = 2,
    Online = 3,
}

// WorkstationController constants in SCP:SL 14.2.9.
const POWERUP_TIME: f64 = 1.0;
const POWERDOWN_TIME: f64 = 2.5;
const UPKEEP_TIME: f64 = 30.0;
const CHECK_TIME: f64 = 5.0;

#[derive(Default)]
pub struct Workstation {
    pub status: Status,
    started: f64,
}

impl Workstation {
    /// `ServerInteract`: only the offline activation collider starts the one-second boot.
    pub fn activate(&mut self, is_activation_collider: bool, now: f64) -> bool {
        if self.status != Status::Offline || !is_activation_collider {
            return false;
        }
        self.status = Status::PoweringUp;
        self.started = now;
        true
    }

    /// Server update. Nearby means any alive player within the 2.4 m axis checks.
    pub fn update(&mut self, now: f64, someone_nearby: bool) -> Option<Status> {
        let elapsed = now - self.started;
        let status = match self.status {
            Status::PoweringUp if elapsed > POWERUP_TIME => Status::Online,
            Status::PoweringDown if elapsed > POWERDOWN_TIME => Status::Offline,
            Status::Online if elapsed >= UPKEEP_TIME => Status::PoweringDown,
            Status::Online if elapsed > CHECK_TIME && someone_nearby => {
                self.started = now;
                return None;
            }
            _ => return None,
        };
        self.started = now;
        self.status = status;
        Some(status)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workstation_access_boot_and_upkeep_follow_server_states() {
        let mut ws = Workstation::default();
        assert!(!ws.activate(false, 10.0));
        assert!(ws.activate(true, 10.0));
        assert_eq!(ws.status, Status::PoweringUp);
        assert_eq!(ws.update(11.0, false), None);
        assert_eq!(ws.update(11.01, false), Some(Status::Online));
        assert_eq!(ws.update(16.1, false), None);
        assert_eq!(ws.update(16.2, true), None);
        assert_eq!(
            ws.update(41.02, false),
            None,
            "a user arriving between polls renews upkeep"
        );
        assert_eq!(
            ws.update(46.2, true),
            Some(Status::PoweringDown),
            "the deadline precedes occupancy"
        );
        assert_eq!(ws.update(48.71, false), Some(Status::Offline));
    }
}
