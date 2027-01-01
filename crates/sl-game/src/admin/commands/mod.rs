//! The command handlers: `RemoteAdminCommandHandler` (Remote Admin panel, `/` on the server
//! console), `GameConsoleCommandHandler` (the server console) and `ClientCommandHandler` (a
//! player's `.` game console commands).
//!
//! Each module lists the commands it ports under the C# class name (`Entry::key`); the
//! handlers register them in the order the game's `LoadGeneratedCommands` does. Classes that
//! are not ported are simply absent.

pub mod dummies;
pub mod facility;
pub mod gameplay;
mod outline;
pub mod players;
pub mod shared;
pub(crate) mod stripdown;
pub mod toys;

use super::command::{CommandDef, Registry};

/// A ported command, keyed by its C# class (`Namespace.Class` where two share a name).
#[derive(Clone, Copy)]
pub struct Entry {
    pub key: &'static str,
    pub def: CommandDef,
}

impl Entry {
    pub const fn new(key: &'static str, def: CommandDef) -> Self {
        Self { key, def }
    }
}

/// `RemoteAdminCommandHandler.LoadGeneratedCommands` order.
pub const REMOTE_ADMIN: &[&str] = &[
    "QueryCommand",
    "CassieClear",
    "AudioPoolDebug",
    "BuildInfoCommand",
    "ConfigCommand",
    "ContactCommand",
    "EchoCommand",
    "ForceStartCommand",
    "GlobalTagCommand",
    "HelloCommand",
    "HelpCommand",
    "HideTagCommand",
    "NextRoundCommand",
    "NoopCommand",
    "PermCommand",
    "PlayersCommand",
    "QuitCommand",
    "RedirectCommand",
    "RefreshCommandsCommand",
    "RestartNextRoundCommand",
    "RidListCommand",
    "ShowTagCommand",
    "SoftRestartCommand",
    "Shared.SrvCfgCommand",
    "StopNextRoundCommand",
    "SubscribeCommand",
    "TpsCommand",
    "UnsubscribeCommand",
    "UptimeRoundsCommand",
    "BanCommand",
    "GbanKickCommand",
    "OfflineBanCommand",
    "UnbanCommand",
    "BringCommand",
    "BypassCommand",
    "CassieAdvancedCommand",
    "CassieCommand",
    "CassieSilentCommand",
    "CassieWordsCommand",
    "ChangeColorCommand",
    "ChangeCustomPlayerInfoCommand",
    "ChangeNameCommand",
    "ClearEffectsCommand",
    "DangerCommand",
    "DestroyToyCommand",
    "DisarmCommand",
    "DisplayNameCommand",
    "EffectCommand",
    "ElevatorCommand",
    "ExecuteAsCommand",
    "ExternalLookupCommand",
    "ForceAttachmentsCommand",
    "ForceRoleCommand",
    "FriendlyFireDetectorCommand",
    "GiveLoadoutCommand",
    "GodCommand",
    "GotoCommand",
    "GrappleCommand",
    "HealCommand",
    "InfiniteEssenceCommand",
    "AddCandyCommand",
    "PlayerInventoryCommand",
    "StripCommand",
    "KeyCommand",
    "KillCommand",
    "LobbyLockCommand",
    "LongerGrappleCommand",
    "MicroHIDMovementEffectCommand",
    "IntercomResetCommand",
    "IntercomSpeakCommand",
    "IntercomTimeoutCommand",
    "NoclipCommand",
    "OutlineCommand",
    "OverchargeCommand",
    "OverwatchCommand",
    "PermissionsManagementCommand",
    "PingCommand",
    "PocketDimensionDebug",
    "RAConfigCommand",
    "RconCommand",
    "ReleaseCommand",
    "ReloadConfigCommand",
    "WaveCommand",
    "RoomTPCommand",
    "RoundLockCommand",
    "RoundTimeCommand",
    "ScaleCommand",
    "AddExperienceCommand",
    "SetExperienceCommand",
    "SetLevelCommand",
    "Scp3114HistoryCommand",
    "SetGravityCommand",
    "SetGroupCommand",
    "SetHealthCommand",
    "SetHiddenSpectatableCommand",
    "SetMaxHealthCommand",
    "SpawnToyCommand",
    "SSSExampleCommand",
    "StareCommand",
    "StateCommand",
    "VersionCommand",
    "VisualizeCollidersCommand",
    "WikiCommand",
    "WarheadCommand",
    "StripdownCommand",
    "ServerEventCommand",
    "IntercomMuteCommand",
    "IntercomTextCommand",
    "IntercomUnmuteCommand",
    "MuteCommand",
    "UnmuteCommand",
    "CustomKeycardCommand",
    "ForceEquipCommand",
    "GiveCommand",
    "RemoveItemCommand",
    "DummiesCommand",
    "CloseDoorCommand",
    "DestroyDoorCommand",
    "DoorsListCommand",
    "DoorTPCommand",
    "LockDoorCommand",
    "LockdownCommand",
    "OpenDoorCommand",
    "RepairDoorCommand",
    "UnlockDoorCommand",
    "DmsCommand",
    "DecontaminationCommand",
    "CleanupCommand",
    "BroadcastCommand",
    "ClearBroadcastCommand",
    "PlayerBroadcastCommand",
    "LineCommand",
    "PocketDimensionCommand",
    "Console.RoundRestartCommand",
    "GiftCommand",
    "TeleportTreeCommand",
];

/// `GameConsoleCommandHandler.LoadGeneratedCommands` order.
pub const GAME_CONSOLE: &[&str] = &[
    "QueryCommand",
    "BufferSizeCommand",
    "PrrCommand",
    "AudioPoolDebug",
    "BuildInfoCommand",
    "ConfigCommand",
    "EchoCommand",
    "ForceStartCommand",
    "HelloCommand",
    "HelpCommand",
    "NextRoundCommand",
    "NoopCommand",
    "PermCommand",
    "PlayersCommand",
    "QuitCommand",
    "RedirectCommand",
    "RefreshCommandsCommand",
    "RestartNextRoundCommand",
    "RidListCommand",
    "SoftRestartCommand",
    "StopNextRoundCommand",
    "SubscribeCommand",
    "UnsubscribeCommand",
    "UptimeRoundsCommand",
    "StripdownCommand",
    "AccuracyStatsCommand",
    "ArgsCommand",
    "LineCommand",
    "DisconnectCommand",
    "HttpInfoCommand",
    "IdCommand",
    "IdleCommand",
    "IpCommand",
    "ItemListCommand",
    "LennyCommand",
    "NetworkStatusCommand",
    "PauseCullingCommand",
    "ReloadTranslationsCommand",
    "RoleListCommand",
    "Scp1509ReceivedStatusCommand",
    "SeedCommand",
    "Console.SrvCfgCommand",
    "PocketDimensionCommand",
    "Console.RoundRestartCommand",
    // SLRusted's own console commands, after the game's.
    "SLRusted.GiveCardCommand",
    "SLRusted.TeleportCommand",
    "SLRusted.DecontaminationTimeCommand",
    "SLRusted.RoleTraceCommand",
];

/// `ClientCommandHandler.LoadGeneratedCommands` order.
pub const CLIENT: &[&str] = &[
    "AudioPoolDebug",
    "ContactCommand",
    "EchoCommand",
    "GlobalTagCommand",
    "GroupsCommand",
    "HelloCommand",
    "HelpCommand",
    "HideTagCommand",
    "NoopCommand",
    "ShowTagCommand",
    "Shared.SrvCfgCommand",
    "Dot.OverwatchCommand",
];

/// "Done! The request affected N player(s)" that most Remote Admin commands reply with.
pub(super) fn affected(n: usize) -> String {
    format!(
        "Done! The request affected {n} player{}",
        if n == 1 { "!" } else { "s!" }
    )
}

/// Every ported command.
pub fn all() -> Vec<Entry> {
    let mut out = Vec::new();
    out.extend(shared::commands());
    out.extend(dummies::commands());
    out.extend(players::commands());
    out.extend(gameplay::commands());
    out.extend(facility::commands());
    out.extend(toys::commands());
    out.push(outline::command());
    out.push(stripdown::command());
    out
}

fn build(order: &[&str], entries: &[Entry]) -> Registry {
    let mut r = Registry::new();
    for key in order {
        if let Some(e) = entries.iter().find(|e| e.key == *key) {
            if e.key == "VersionCommand" {
                r.register_stock_version(e.def);
            } else {
                r.register(e.def);
            }
        }
    }
    r
}

/// The three command handlers.
pub struct Handlers {
    pub remote_admin: Registry,
    pub game_console: Registry,
    pub client: Registry,
}

impl Handlers {
    pub fn get(&self, kind: super::HandlerKind) -> &Registry {
        match kind {
            super::HandlerKind::RemoteAdmin => &self.remote_admin,
            super::HandlerKind::GameConsole => &self.game_console,
            super::HandlerKind::Client => &self.client,
        }
    }
}

impl Handlers {
    pub fn new() -> Self {
        let entries = all();
        Self {
            remote_admin: build(REMOTE_ADMIN, &entries),
            game_console: build(GAME_CONSOLE, &entries),
            client: build(CLIENT, &entries),
        }
    }
}

impl Default for Handlers {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_ported_command_belongs_to_a_handler() {
        let entries = all();
        for e in &entries {
            assert!(
                REMOTE_ADMIN.contains(&e.key)
                    || GAME_CONSOLE.contains(&e.key)
                    || CLIENT.contains(&e.key),
                "{} is not registered by any handler",
                e.key
            );
            assert_eq!(
                entries.iter().filter(|o| o.key == e.key).count(),
                1,
                "{} is ported twice",
                e.key
            );
        }
        // Registering panics on duplicate names or aliases.
        let _ = Handlers::new();
    }

    #[test]
    fn pb1_elevator_help_includes_the_native_target_argument() {
        let handlers = Handlers::new();
        for entry in ["elevator", "LIFT", "elev", "el", "lt"] {
            let elevator = handlers.remote_admin.get(entry).expect("PB1 RA elevator");
            assert_eq!(elevator.name, "elevator");
            assert_eq!(
                elevator.display_usage(),
                "[list/lock/send/teleport/unlock] [Elevator ID / \"all\"] "
            );
            assert!(handlers.game_console.get(entry).is_none());
            assert!(handlers.client.get(entry).is_none());
        }
    }

    #[test]
    fn pb1_random_gift_and_alias_are_remote_admin_only() {
        let handlers = Handlers::new();
        for name in ["gift", "ADDGIFT"] {
            let command = handlers.remote_admin.get(name).expect("PB1 RA gift");
            assert_eq!(command.name, "gift");
            assert_eq!(command.usage, Some(&["%player%"][..]));
            assert!(handlers.game_console.get(name).is_none());
            assert!(handlers.client.get(name).is_none());
        }
    }

    #[test]
    fn pb2_command_parity_preserves_handler_scope() {
        let handlers = Handlers::new();
        assert_eq!(
            handlers.remote_admin.get("version").unwrap().name,
            "buildinfo"
        );
        // Stock RA registers the primary VersionCommand separately, but its
        // BuildInfo alias wins dispatch; Game Console only has the alias.
        assert_eq!(
            handlers
                .remote_admin
                .all()
                .iter()
                .filter(|command| command.name == "version")
                .count(),
            1
        );
        assert!(
            !handlers
                .game_console
                .all()
                .iter()
                .any(|command| command.name == "version")
        );
        assert!(handlers.client.get("version").is_none());
        assert_eq!(
            handlers.game_console.get("version").unwrap().name,
            "buildinfo"
        );
        assert_eq!(
            handlers.game_console.get("netstat").unwrap().name,
            "networkstatus"
        );
        assert_eq!(handlers.game_console.get("myip").unwrap().name, "ip");
        for name in [
            "grapple",
            "micromovementeffect",
            "outlineeffect",
            "teleporttree",
        ] {
            assert!(handlers.remote_admin.get(name).is_some(), "{name}");
            assert!(handlers.client.get(name).is_none());
        }
        let stripdown = handlers.remote_admin.get("stripdown").unwrap();
        let subs = stripdown.subcommands.unwrap()();
        for name in ["object", "component", "value", "print"] {
            assert!(subs.get(name).is_some());
        }
        assert!(handlers.client.get("audiopoolingdebug").is_some());
    }

    #[test]
    fn slrusted_console_commands_are_server_console_only() {
        let h = Handlers::new();
        for name in ["tp", "decontime", "givecard"] {
            assert!(h.game_console.get(name).is_some(), "{name} on the console");
            assert!(
                h.remote_admin.get(name).is_none(),
                "{name} not in Remote Admin"
            );
            assert!(
                h.client.get(name).is_none(),
                "{name} not in the game console"
            );
        }
    }
}
