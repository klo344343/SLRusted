//! Player gameplay commands: roles (`ForceRoleCommand`, overwatch), items (`GiveCommand`,
//! `StripCommand`, `ForceEquipCommand`, `RemoveItemCommand`, `PlayerInventoryCommand`), health
//! (`HealCommand`, `SetHealthCommand`, `KillCommand`), effects (`EffectCommand`,
//! `ClearEffectsCommand`), admin flags (`GodCommand`, `NoclipCommand`, `BypassCommand`),
//! custody (`DisarmCommand`, `ReleaseCommand`), names (`ChangeNameCommand`,
//! `DisplayNameCommand`, `ChangeCustomPlayerInfoCommand`), scale (`ScaleCommand`), SCP
//! subroutines (`StareCommand`, `StateCommand`, `Scp3114HistoryCommand`, the SCP-079 experience
//! and level commands) and teleports (`BringCommand`, `GotoCommand`).

use sl_admin::logs::{LogType, Module};
use sl_admin::permissions::perm;
use sl_net::ConnectionId;

use super::{Entry, affected};
use crate::admin::command::{CommandDef, Outcome, Registry};
use crate::admin::text::{format_float_fixed, parse_float, parse_float_any};
use crate::admin::{Ctx, Sender, targets};
use crate::roles::{is_supported, role, role_display_name, role_name};
use crate::session::admin::admin_flag;

pub fn commands() -> Vec<Entry> {
    vec![
        Entry::new(
            "ForceRoleCommand",
            CommandDef::new("forcerole", "Forces a player to a specified role.", force_role)
                .aliases(&["fc", "fr", "forceclass"])
                .usage(&["%player%", "%role%"]),
        ),
        Entry::new(
            "GiveCommand",
            CommandDef::new("give", "Give player(s) a specified item.", give)
                .usage(&["%player%", "%item%"]),
        ),
        Entry::new(
            "GiveLoadoutCommand",
            CommandDef::new(
                "giveloadout",
                "Grant target(s) the specified role's loadout.",
                give_loadout,
            )
            .aliases(&["sendloadout", "giveinventory", "grantloadout"])
            .usage(&["%player%", "%role%"]),
        ),
        Entry::new(
            "CustomKeycardCommand",
            CommandDef::new(
                "customkeycard",
                "Give player(s) a custom keycard.",
                custom_keycard,
            )
            .aliases(&["ckeycard"])
            .usage(&["%player%", "KeycardType"]),
        ),
        Entry::new(
            "KeyCommand",
            CommandDef::new(
                "enkey",
                "Displays an encryption key of a selected player(s).",
                enkey,
            )
            .hidden()
            .usage(&["%player%"]),
        ),
        Entry::new(
            "ChangeNameCommand",
            CommandDef::new(
                "setname",
                "Changes or resets player's name.",
                set_name,
            )
            .aliases(&["setnickname", "setnick"])
            .usage(&["%player%", "new name (optional)"]),
        ),
        Entry::new(
            "DisplayNameCommand",
            CommandDef::new("name", "Displays player's name.", display_name)
                .aliases(&["nickname", "nick"])
                .usage(&["%player%"]),
        ),
        Entry::new(
            "ChangeCustomPlayerInfoCommand",
            CommandDef::new(
                "custominfo",
                "Allows to quickly change the custom info string of a player",
                custom_info,
            )
            .aliases(&["customi", "cinfo"])
            .usage(&["%player%", "text (optional)"]),
        ),
        Entry::new(
            "ScaleCommand",
            CommandDef::new(
                "scalechange",
                "Changes scale of specified player(s). Affects hitboxes.",
                scale_change,
            )
            .aliases(&["changescale"])
            .usage(&["%player%", "X", "Y", "Z"]),
        ),
        Entry::new(
            "AddCandyCommand",
            CommandDef::new("addcandy", "Adds specific candies to player(s) bags.", add_candy)
                .aliases(&["candy", "trickortreat"])
                .usage(&["%player%", "%item%"]),
        ),
        Entry::new(
            "StripCommand",
            CommandDef::new("strip", "Clears the specified player(s) inventory.", strip)
                .aliases(&["clear"])
                .usage(&["%player%"]),
        ),
        Entry::new(
            "HealCommand",
            CommandDef::new("heal", "Heals player(s) a specified amount.", heal)
                .usage(&["%player%", "Amount (0 = full)"]),
        ),
        Entry::new(
            "SetHealthCommand",
            CommandDef::new(
                "hp",
                "Sets the player(s) health to the specified amount.",
                set_health,
            )
            .aliases(&["sethealth", "sethp"])
            .usage(&["%player%", "Amount"]),
        ),
        Entry::new(
            "PocketDimensionCommand",
            CommandDef::new(
                "pocketdimension",
                "Banishes yourself to the pocket dimension.",
                pocket_dimension,
            )
            .aliases(&["pocketdim", "shadowrealm", "pd"]),
        ),
        Entry::new(
            "ForceEquipCommand",
            CommandDef::new(
                "forceequip",
                "Forces player to equip item of provided type (if any exists in the inventory).",
                force_equip,
            )
            .aliases(&["fequip", "forceeq"])
            .usage(&["%player%", "%item%"]),
        ),
        Entry::new(
            "RemoveItemCommand",
            CommandDef::new(
                "removeitem",
                "Remove the specified item from the player(s) inventory.",
                remove_item,
            )
            .usage(&["%player%", "%item%"]),
        ),
        Entry::new(
            "PlayerInventoryCommand",
            CommandDef::new(
                "playerinventory",
                "Displays players inventory.",
                player_inventory,
            )
            .aliases(&["playerinv", "pinv", "pinventory"])
            .usage(&["%player%"]),
        ),
        Entry::new(
            "PocketDimensionDebug",
            CommandDef::new(
                "pddebug",
                "If true SCP-106s Pocket Dimension has 100% chance for you to escape.",
                pocket_dimension_debug,
            )
            .aliases(&["106debug"])
            .usage(&["enable/disable (Leave blank for toggle)"]),
        ),
        Entry::new(
            "ExecuteAsCommand",
            CommandDef::new(
                "executeas",
                "Runs a command as another player.",
                execute_as,
            )
            .aliases(&["runas"])
            .usage(&["%player%", "Command"]),
        ),
        Entry::new(
            "EffectCommand",
            CommandDef::new(
                "effect",
                "Applies a status effect to player(s).",
                effect,
            )
            .aliases(&["pfx"])
            .usage(&["EffectName", "Intensity", "Duration", "%player%"]),
        ),
        Entry::new(
            "ClearEffectsCommand",
            CommandDef::new(
                "cleareffects",
                "Clears all status effects from the specified player(s).",
                clear_effects,
            )
            .aliases(&["cfx", "clearfx"])
            .usage(&["%player%"]),
        ),
        Entry::new(
            "DangerCommand",
            CommandDef::new(
                "danger",
                "Outputs the currently active dangers of the specified player.",
                danger,
            )
            .usage(&["%player%"]),
        ),
        Entry::new(
            "ForceAttachmentsCommand",
            CommandDef::new(
                "forceattachments",
                "Forces certain attachments code on the currently equipped weapon.",
                force_attachments,
            )
            .aliases(&["forceatt"])
            .usage(&["Attachments Code (Optional)"]),
        ),
        Entry::new(
            "SetMaxHealthCommand",
            CommandDef::new(
                "maxhp",
                "Sets the player(s) maximum health to the specified amount.",
                set_max_health,
            )
            .aliases(&["setmaxhealth", "setmaxhp"])
            .usage(&["%player%", "Amount"]),
        ),
        Entry::new(
            "KillCommand",
            CommandDef::new("kill", "Kills the specified player(s).", kill).usage(&["PlayerId"]),
        ),
        Entry::new(
            "DisarmCommand",
            CommandDef::new(
                "disarm",
                "Force disarming player(s), no matter if they have been cuffed before. They can be released only with RELEASE command.",
                disarm,
            )
            .aliases(&["da"])
            .usage(&["%player%"]),
        ),
        Entry::new(
            "ReleaseCommand",
            CommandDef::new(
                "release",
                "Releases the specified disarmed player(s).",
                release,
            )
            .aliases(&["free"])
            .usage(&["%player%"]),
        ),
        Entry::new(
            "GodCommand",
            CommandDef::new(
                "god",
                "Changes the status of god mode for the specified player(s).",
                god,
            )
            .usage(&["%player%", "enable/disable (Leave blank for toggle)"]),
        ),
        Entry::new(
            "NoclipCommand",
            CommandDef::new(
                "noclip",
                "Toggles noclip on the selected player(s). Press the Left Alt key (by default) to toggle, use scroll to change speed.",
                noclip,
            )
            .aliases(&["n", "nc"])
            .usage(&["%player%", "enable/disable (Leave blank for toggle)"]),
        ),
        Entry::new(
            "BypassCommand",
            CommandDef::new(
                "bypass",
                "Changes the status of bypass mode for the specified player(s).",
                bypass,
            )
            .aliases(&["bm"])
            .usage(&["%player%", "enable/disable (Leave blank for toggle)"]),
        ),
        Entry::new(
            "OverwatchCommand",
            CommandDef::new(
                "overwatch",
                "Changes the status of overwatch mode for the specified player(s).",
                overwatch,
            )
            .aliases(&["ovr"])
            .usage(&["%player%", "enable/disable (Leave blank for toggle)"]),
        ),
        Entry::new(
            "Dot.OverwatchCommand",
            CommandDef::new("overwatch", "Toggle overwatch mode.", dot_overwatch)
                .aliases(&["ovr", "ow"])
                .subcommands(dot_overwatch_subcommands),
        ),
        Entry::new(
            "SetGravityCommand",
            CommandDef::new(
                "setgravity",
                "Sets player(s) gravity to specified value",
                set_gravity,
            )
            .usage(&["%player%", "X", "Y", "Z"]),
        ),
        Entry::new(
            "SetHiddenSpectatableCommand",
            CommandDef::new(
                "setspectatable",
                "Forcefully hides a player from a spectator list",
                set_spectatable,
            )
            .aliases(&["setspectvis", "hidespectator", "hidespec"])
            .usage(&["%player%", "Hidden (True/False)"]),
        ),
        Entry::new(
            "BringCommand",
            CommandDef::new(
                "bring",
                "Brings the specified player(s) to your position.",
                bring,
            )
            .usage(&["%player%"]),
        ),
        Entry::new(
            "RoomTPCommand",
            CommandDef::new(
                "roomtp",
                "Teleports you to a room.",
                room_tp,
            )
            .aliases(&["rtp", "ridtp"])
            .usage(&["RoomID"]),
        ),
        Entry::new(
            "LineCommand",
            CommandDef::new(
                "line",
                "Controls or displays information about the Wave system.",
                line,
            )
            .aliases(&["debugline", "drawline", "drawableline", "lines"])
            .usage(&["help/toggle/test/duration", "[value]"])
            .subcommands(line_subcommands),
        ),
        Entry::new(
            "FriendlyFireDetectorCommand",
            CommandDef::new(
                "friendlyfiredetector",
                "Friendly fire detection and logging",
                friendly_fire_detector,
            )
            .aliases(&["tk", "tkd", "teamkilldetector", "ffd"])
            .usage(&["Player ID or Name/status/pause/unpause>"]),
        ),
        Entry::new(
            "StareCommand",
            CommandDef::new(
                "stare",
                "Forces yourself to be stared at as SCP-173, look at a fake human as 049-2 or enable rage cycle as 096.",
                stare,
            )
            .usage(&["Time=Duration"]),
        ),
        Entry::new(
            "StateCommand",
            CommandDef::new(
                "096state",
                "Prints which state you are in server-side as 096.",
                state096,
            )
            .aliases(&["state096", "state"])
            .usage(&["a"]),
        ),
        Entry::new(
            "Scp3114HistoryCommand",
            CommandDef::new(
                "scp3114history",
                "Prints identity history of SCP-3114.",
                scp3114history,
            )
            .aliases(&["3114history", "history3114", "historyscp3114"])
            .usage(&["Instance ID (if multiple recorded)"]),
        ),
        Entry::new(
            "GotoCommand",
            CommandDef::new("goto", "Teleports you to the specified player.", goto)
                .usage(&["%player%"]),
        ),
        Entry::new(
            "AddExperienceCommand",
            CommandDef::new(
                "addexperience",
                "Adds the specified experience of the player playing as SCP-079.",
                add_experience,
            )
            .aliases(&["addexp", "add079exp", "addxp"])
            .usage(&["%player%", "Experience"]),
        ),
        Entry::new(
            "SetExperienceCommand",
            CommandDef::new(
                "setexperience",
                "Sets the experience of the player playing as SCP-079.",
                set_experience,
            )
            .aliases(&["setexp", "set079exp", "setxp", "exp"])
            .usage(&["%player%", "New Experience"]),
        ),
        Entry::new(
            "SetLevelCommand",
            CommandDef::new(
                "setlevel",
                "Sets the level of the player playing as SCP-079.",
                set_level,
            )
            .aliases(&["settier", "level", "lvl"])
            .usage(&["%player%", "New Level"]),
        ),
        Entry::new(
            "Scp1509ReceivedStatusCommand",
            CommandDef::new("1509", "poggers", scp1509_received_status).hidden(),
        ),
    ]
}

fn def_of(name: &str) -> CommandDef {
    commands()
        .into_iter()
        .map(|e| e.def)
        .find(|c| c.name == name)
        .expect("command defined in this module")
}

/// `StareCommand`: a simulated stare for the sender's SCP role.
fn stare(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_any_permission(
        sender,
        &[perm::FORCECLASS_SELF, perm::FORCECLASS_WITHOUT_RESTRICTIONS],
    ) {
        return (false, e);
    }
    let Sender::Player(conn) = sender else {
        return (false, "Only players can run this command.".to_owned());
    };
    let conn = *conn;
    if args.is_empty() {
        return not_enough("stare", 1);
    }
    let Some(duration) = parse_float(args[0]) else {
        return (
            false,
            "To execute this command provide the duration!
Usage: stare Time=Duration"
                .to_owned(),
        );
    };
    let role = ctx.session.roles.get(&conn).map_or(-1, |p| p.role);
    if role == role::SCP_173 {
        if !ctx.session.scp173_set_simulated_stare(conn, duration) {
            return (false, "SCP-173's observers tracker not found!".to_owned());
        }
        return (true, "SCP-173 stared at successfully!".to_owned());
    }
    if role == role::SCP_049_2 {
        if !ctx.session.scp0492_set_simulated_stare(conn, duration) {
            return (false, "SCP-049-2's vision tracker not found!".to_owned());
        }
        return (
            true,
            "SCP-049-2 targeting a fake human successfully!".to_owned(),
        );
    }
    if role == role::SCP_096 {
        if !ctx.session.scp096_try_enable_input(
            conn,
            f64::from(duration),
            ctx.players,
            ctx.world,
            ctx.server,
            ctx.now,
        ) {
            return (false, "SCP-096's rage cycle ability not found!".to_owned());
        }
        return (
            true,
            "SCP-096's rage cycle has begun, you can now ENRAGE!".to_owned(),
        );
    }
    // The original logs the (null) response and replies with nothing.
    game_changing(ctx, &format!("{}'s ", ctx.log_name(sender)));
    (true, String::new())
}

/// `StateCommand` (`096state`).
fn state096(_args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_any_permission(
        sender,
        &[perm::FORCECLASS_SELF, perm::FORCECLASS_WITHOUT_RESTRICTIONS],
    ) {
        return (false, e);
    }
    let Sender::Player(conn) = sender else {
        return (false, "Only players can run this command.".to_owned());
    };
    let Some((rage, ability)) = ctx.session.scp096_state(*conn) else {
        return (false, "You must be SCP-096 to use this command.".to_owned());
    };
    let response =
        format!("Your current state server-side is: RageState: {rage} | AbilityState: {ability}");
    game_changing(ctx, &format!("{}'s {response}", ctx.log_name(sender)));
    (true, response)
}

/// `Scp3114HistoryCommand`.
fn scp3114history(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    let specific = args.first().map(|a| a.parse::<i32>().unwrap_or(-1));
    let text = ctx.session.scp3114_history().print(specific, ctx.now, |r| {
        crate::scp3114_history::colored_role_name(
            r,
            ctx.session
                .spawnpoints
                .stats(i32::from(r))
                .and_then(|s| s.role_color),
        )
    });
    (true, text)
}

/// `FriendlyFireDetectorCommand` (`friendlyfiredetector`, `tk`, `tkd`, `teamkilldetector`,
/// `ffd`): `status`, `pause`, `unpause` or one player's counters.
fn friendly_fire_detector(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if args.is_empty() {
        return not_enough_invoked(ctx, "friendlyfiredetector", 1);
    }
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    match args[0] {
        "status" => {
            let paused = ctx.session.friendly_fire().paused();
            return (true, crate::admin::detector::status_text(paused));
        }
        "pause" => {
            if ctx.session.friendly_fire().paused() {
                return (
                    false,
                    "Friendly fire detector is already paused.".to_owned(),
                );
            }
            ctx.session.set_friendly_fire_paused(true);
            game_changing(
                ctx,
                &format!("{} paused Friendly Fire Detector.", ctx.log_name(sender)),
            );
            return (true, "Friendly fire detector has been paused.".to_owned());
        }
        "unpause" => {
            if !ctx.session.friendly_fire().paused() {
                return (false, "Friendly fire detector is not paused.".to_owned());
            }
            ctx.session.set_friendly_fire_paused(false);
            game_changing(
                ctx,
                &format!(
                    "{} unpaused paused Friendly Fire Detector.",
                    ctx.log_name(sender)
                ),
            );
            return (true, "Friendly fire detector has been unpaused.".to_owned());
        }
        _ => {}
    }
    let targets = targets::process(ctx, args, 0, false);
    // `RAUtils.ProcessPlayerIdOrNamesList` returns an empty list (not null) for an unknown
    // selector: both zero and multiple targets take the "exact one" branch in C#.
    if targets.players.len() != 1 {
        return (
            false,
            "FFD command requires exact one selected player, not an array of players!".to_owned(),
        );
    }
    let target = targets.players[0];
    let config = ctx.session.friendly_fire().config();
    let stats = ctx.session.friendly_fire().stats(target);
    (
        true,
        crate::admin::detector::stats_text(&stats, config.window, config.spawn_window),
    )
}

fn not_enough(name: &str, count: usize) -> Outcome {
    not_enough_with(name, name, count)
}

/// The C# response quotes `arguments.Array[0]`, i.e. the alias the sender typed, while the
/// usage hint comes from the canonical command definition.
fn not_enough_invoked(ctx: &Ctx, name: &str, count: usize) -> Outcome {
    let invoked = if ctx.invoked_as.is_empty() {
        name
    } else {
        &ctx.invoked_as
    };
    not_enough_with(invoked, name, count)
}

fn not_enough_with(invoked: &str, name: &str, count: usize) -> Outcome {
    let plural = if count == 1 { "argument" } else { "arguments" };
    (
        false,
        format!(
            "To execute this command provide at least {count} {plural}!\nUsage: {invoked} {}",
            def_of(name).display_usage()
        ),
    )
}

fn game_changing(ctx: &mut Ctx, text: &str) {
    ctx.server_log(
        Module::Administrative,
        text,
        LogType::RemoteAdminActivityGameChanging,
    );
}

/// `{sender} {verb} player{s} {names}.`, the summary line several commands log.
fn log_players(ctx: &mut Ctx, sender: &Sender, verb: &str, names: &[String]) {
    if names.is_empty() {
        return;
    }
    let text = format!(
        "{} {verb} player{}{}.",
        ctx.log_name(sender),
        if names.len() == 1 { " " } else { "s " },
        names.join(", ")
    );
    game_changing(ctx, &text);
}

/// `SetHiddenSpectatableCommand`: hides or shows players in every spectator list
/// (`SpectatableVisibilityManager.SetHidden`).
fn set_spectatable(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::VANISH) {
        return (false, e);
    }
    if args.len() != 2 {
        return (false, "Please enter all required arguments!".to_owned());
    }
    let Some(hidden) = crate::admin::text::parse_bool(args[1]) else {
        return (
            false,
            "Please provide visibility option as true/false".to_owned(),
        );
    };
    let t = targets::process(ctx, args, 0, false);
    let count = t.players.len();
    for target in t.players {
        ctx.session
            .set_spectatable_hidden(target, hidden, ctx.players, ctx.server, ctx.now);
    }
    (
        true,
        format!(
            "Set new hidden state of {count} players to {}",
            if hidden { "True" } else { "False" }
        ),
    )
}

/// `SetGravityCommand`: the gravity vector of a player, as three numbers. Its arguments are
/// read like the original's (`arguments.ElementAt(1..3)`), so exactly one target argument works.
fn set_gravity(args: &[&str], _sender: &Sender, ctx: &mut Ctx) -> Outcome {
    const USAGE: &str = "To execute this command provide 4 arguments!
Usage: setgravity %player% X Y Z";
    if args.len() < 4 {
        return (false, USAGE.to_owned());
    }
    let t = targets::process(ctx, args, 0, false);
    if t.players.is_empty() {
        return (false, USAGE.to_owned());
    }
    let mut gravity = [0.0f32; 3];
    for (i, axis) in ["X", "Y", "Z"].into_iter().enumerate() {
        match args[i + 1].parse::<f32>() {
            Ok(v) => gravity[i] = v,
            Err(_) => {
                return (
                    false,
                    format!(
                        "Unable to parse {} to a decimal number for {axis} value",
                        args[i + 1]
                    ),
                );
            }
        }
    }
    let count = t.players.len();
    for target in t.players {
        ctx.session
            .set_gravity(target, gravity, ctx.players, ctx.server, ctx.now);
    }
    (
        true,
        format!(
            "Set gravity of {count} player{} to {}",
            if count == 1 { "" } else { "s" },
            unity_vector(gravity)
        ),
    )
}

/// `Vector3.ToString()`: the components with one decimal, in `(x, y, z)` form.
fn unity_vector(v: [f32; 3]) -> String {
    format!("({:.1}, {:.1}, {:.1})", v[0], v[1], v[2])
}

/// `ForceRoleCommand.HasPerms`.
fn force_role_permissions(target: i8, own: bool) -> &'static [u64] {
    match target {
        role::SPECTATOR if own => &[
            perm::FORCECLASS_WITHOUT_RESTRICTIONS,
            perm::FORCECLASS_TO_SPECTATOR,
            perm::FORCECLASS_SELF,
            perm::OVERWATCH,
        ],
        role::SPECTATOR => &[
            perm::FORCECLASS_WITHOUT_RESTRICTIONS,
            perm::FORCECLASS_TO_SPECTATOR,
        ],
        _ if own => &[perm::FORCECLASS_WITHOUT_RESTRICTIONS, perm::FORCECLASS_SELF],
        _ => &[perm::FORCECLASS_WITHOUT_RESTRICTIONS],
    }
}

fn check_force_role(ctx: &Ctx, sender: &Sender, target: i8, own: bool) -> Result<(), String> {
    if target == role::OVERWATCH {
        ctx.check_permission(sender, perm::OVERWATCH)?;
        if own {
            return Ok(());
        }
        return ctx.check_any_permission(
            sender,
            &[
                perm::FORCECLASS_WITHOUT_RESTRICTIONS,
                perm::FORCECLASS_TO_SPECTATOR,
            ],
        );
    }
    ctx.check_any_permission(sender, force_role_permissions(target, own))
}

/// A role by `RoleTypeId` name (ignoring case) or number, with a template.
///
/// Difference from C#: an unknown name fails. The official `TryParseRole` falls back to the
/// first role whose translated name differs from the text, so any word picks some role.
fn parse_role_arg(ctx: &Ctx, text: &str) -> Option<i8> {
    let value = ctx.schema.enum_value("RoleTypeId", text)?;
    let r = i8::try_from(value).ok()?;
    (r != role::NONE && r != role::CUSTOM_ROLE).then_some(r)
}

/// `PlayerRoleManager.ServerSetRole(role, RemoteAdmin)`.
fn set_role(ctx: &mut Ctx, conn: ConnectionId, r: i8, reason: &'static str) {
    let mut rng = rand::thread_rng();
    ctx.session.set_role_with_context(
        conn,
        r,
        ctx.players,
        ctx.world,
        ctx.server,
        ctx.now,
        &mut rng,
        "remote_admin",
        reason,
    );
}

/// `RoleSpawnFlags.AssignInventory`.
/// `ForceRoleCommand.ProvideRoleFlag` and `GiveLoadoutCommand.ProvideRoleFlag`: the argument
/// after the role is a `byte` of `RoleSpawnFlags`, passed through unchanged (15.0 added the
/// `ShowIntroScreen` bit). An absent or invalid value is `All`.
fn role_spawn_flags(rest: Option<&[String]>) -> u8 {
    let Some(text) = rest.and_then(|args| args.get(1)) else {
        return crate::roles::spawn_flags::ALL;
    };
    // `byte.TryParse` ignores surrounding whitespace and rejects values outside 0..=255.
    text.trim()
        .parse::<u8>()
        .unwrap_or(crate::roles::spawn_flags::ALL)
}

/// `PlayerRoleManager.ServerSetRole(role, RemoteAdmin, spawnFlags)`.
fn set_role_with_flags(
    ctx: &mut Ctx,
    conn: ConnectionId,
    r: i8,
    spawn_flags: u8,
    reason: &'static str,
) {
    let mut rng = rand::thread_rng();
    ctx.session.set_role_with_flags_and_context(
        conn,
        r,
        spawn_flags,
        ctx.players,
        ctx.world,
        ctx.server,
        ctx.now,
        &mut rng,
        "remote_admin",
        reason,
    );
}

/// `ForceRoleCommand`. The RA Role Management menu appends a `RoleSpawnFlags` byte, so the
/// spawnpoint and the loadout are independent switches of the same `ServerSetRole` call.
fn force_role(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if args.len() < 2 {
        return not_enough("forcerole", 2);
    }
    let t = targets::process(ctx, args, 0, false);
    let own = matches!(sender, Sender::Player(c) if t.players == [*c]);
    let Some(r) = t
        .rest
        .as_ref()
        .and_then(|a| a.first())
        .and_then(|a| parse_role_arg(ctx, a))
    else {
        return (false, "Invalid role ID / name.".to_owned());
    };
    if let Err(e) = check_force_role(ctx, sender, r, own) {
        return (false, e);
    }
    if !is_supported(r) {
        return (
            false,
            format!("{} is not ported to this server yet.", role_name(r)),
        );
    }
    // Without its extracted data the Chaos car would spawn with no relay;
    // refuse explicitly instead of assigning a half-initialized role.
    if r == role::DRIVABLE_CHAOS_CAR && !ctx.session.chaoscar_available() {
        return (
            false,
            "DrivableChaosCar is unavailable: role data is missing.".to_owned(),
        );
    }
    // Without the disguise registry SCP-953 would spawn with no abilities;
    // refuse explicitly instead of assigning a half-initialized role.
    if r == role::SCP_953 && !ctx.session.scp953_available() {
        return (
            false,
            "SCP-953 is unavailable: disguise registry data is missing.".to_owned(),
        );
    }
    let any_not_overwatch = t
        .players
        .iter()
        .any(|c| ctx.session.role(*c).map_or(role::NONE, |s| s.role) != role::OVERWATCH);
    let spawn_flags = role_spawn_flags(t.rest.as_deref());
    // Record how RA resolved the target: numeric ids are player ids, not connection ids.
    let target_note = match args[0].chars().next() {
        Some(c) if c.is_numeric() => "ra_target_by_player_id",
        Some(_) => "ra_target_by_nickname",
        None => "ra_target_empty",
    };
    let mut count = 0;
    for target in t.players {
        let current = ctx.session.role(target).map_or(role::NONE, |s| s.role);
        if any_not_overwatch && current == role::OVERWATCH {
            continue;
        }
        ctx.session.note_next_role_change(target_note);
        set_role_with_flags(ctx, target, r, spawn_flags, "forcerole");
        let text = format!(
            "{} changed role of player {} to {}.",
            ctx.log_name(sender),
            ctx.logged_name(target),
            role_name(r)
        );
        ctx.server_log(
            Module::ClassChange,
            &text,
            LogType::RemoteAdminActivityGameChanging,
        );
        count += 1;
    }
    (
        true,
        format!(
            "Done! Changed role of {count} player{} to {}!",
            if count == 1 { "" } else { "s" },
            role_name(r)
        ),
    )
}

/// `GiveCommand.ParseItems`: `id.id.id`, numbers of defined `ItemType` members only.
fn parse_items(ctx: &Ctx, text: &str) -> Vec<i32> {
    text.split('.')
        .filter_map(|p| p.parse::<i32>().ok())
        .filter(|n| *n >= 0 && ctx.schema.enum_name("ItemType", i64::from(*n)).is_some())
        .collect()
}

/// `GiveCommand.AddItem`: `ServerAddItem(id, AdminCommand)`. Ammo becomes reserve ammo
/// (`AmmoItem.OnAdded` adds the drop model's `SavedAmmo`).
fn add_item(ctx: &mut Ctx, sender: &Sender, conn: ConnectionId, item: i32) -> Result<(), String> {
    let name = ctx
        .schema
        .enum_name("ItemType", i64::from(item))
        .unwrap_or("?")
        .to_owned();
    let given = match ctx.session.inventories_mut() {
        Some(inv) => {
            let amount = if inv.is_ammo(item) {
                inv.ammo_drop_amount(item)
            } else {
                0
            };
            inv.give(
                conn,
                item,
                amount,
                ctx.players,
                ctx.world,
                ctx.server,
                ctx.now,
            )
        }
        None => None,
    };
    let text = format!(
        "{} gave {name} to {}.",
        ctx.log_name(sender),
        ctx.logged_name(conn)
    );
    game_changing(ctx, &text);
    given.map(|_| ()).ok_or_else(|| {
        format!("Could not add {name}. Inventory is full or the item is not defined.")
    })
}

/// `GiveCommand`.
fn give(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::GIVING_ITEMS) {
        return (false, e);
    }
    if args.len() < 2 {
        return not_enough("give", 2);
    }
    let t = targets::process(ctx, args, 0, false);
    let Some(first) = t.rest.as_ref().and_then(|r| r.first()) else {
        return (false, "You must specify item(s) to give.".to_owned());
    };
    let items = parse_items(ctx, first);
    if items.is_empty() {
        return (false, "You didn't input any items.".to_owned());
    }
    let (mut failures, mut done) = (0, 0);
    let mut last = String::new();
    for target in t.players {
        let mut failed = false;
        for &item in &items {
            if let Err(e) = add_item(ctx, sender, target, item) {
                failed = true;
                last = e;
                break;
            }
        }
        if failed {
            failures += 1;
        } else {
            done += 1;
        }
    }
    if failures == 0 {
        (true, affected(done))
    } else {
        (
            true,
            format!("Failed to execute the command! Failures: {failures}\nLast error log:\n{last}"),
        )
    }
}

/// `GiveLoadoutCommand`. The C# `TryParseRole` name fallback is inverted (`!string.Equals`
/// accepts the first non-matching role); only the `Enum.TryParse<RoleTypeId>` path is ported.
fn give_loadout(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if args.len() < 2 {
        return not_enough("giveloadout", 2);
    }
    if let Err(e) = ctx.check_permission(sender, perm::GIVING_ITEMS) {
        return (false, e);
    }
    if !ctx.session.round_started() {
        return (
            false,
            "Please start round before using this command.".to_owned(),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    let Some(role_arg) = t.rest.as_ref().and_then(|a| a.first()) else {
        return (false, "Invalid role ID / name.".to_owned());
    };
    let Some(r) = parse_role_arg(ctx, role_arg) else {
        return (false, "Invalid role ID / name.".to_owned());
    };
    if !crate::inventory::has_defined_loadout(r) {
        return (
            false,
            "Specified role does not have a defined inventory.".to_owned(),
        );
    }
    // `ProvideRoleFlag`: only `AssignInventory` matters for this command.
    let reset_inventory =
        role_spawn_flags(t.rest.as_deref()) & crate::roles::spawn_flags::ASSIGN_INVENTORY != 0;
    let mut count = 0;
    for target in t.players {
        if let Some(inv) = ctx.session.inventories_mut() {
            inv.grant_loadout_admin(
                target,
                r,
                reset_inventory,
                ctx.players,
                ctx.world,
                ctx.server,
                ctx.now,
            );
        }
        let text = format!(
            "{} gave {} the loadout of {}.",
            ctx.log_name(sender),
            ctx.logged_name(target),
            role_name(r)
        );
        ctx.server_log(
            Module::ClassChange,
            &text,
            LogType::RemoteAdminActivityGameChanging,
        );
        count += 1;
    }
    (
        true,
        format!(
            "Done! Given {}'s loadout to {count} player{}!",
            role_display_name(r),
            if count == 1 { "" } else { "s" }
        ),
    )
}

/// `CustomKeycardCommand`: a customizable keycard whose details are parsed from the
/// arguments after the keycard type, in prefab Details order.
fn custom_keycard(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::GIVING_ITEMS) {
        return (false, e);
    }
    if args.is_empty() {
        return (
            false,
            "Please provide players to give the keycard to.".to_owned(),
        );
    }
    // TryParseKeycard: an ItemType name that is a customizable KeycardItem.
    let customizable = |ctx: &Ctx, item_type: i32| {
        ctx.session
            .inventories()
            .and_then(|inv| inv.keycard_details(item_type))
            .is_some_and(|details| details.iter().any(|d| d.ends_with("CustomPermsDetail")))
    };
    let keycard = args
        .get(1)
        .and_then(|a| ctx.schema.enum_value("ItemType", a))
        .map(|v| v as i32)
        .filter(|&t| customizable(ctx, t));
    let Some(item_type) = keycard else {
        // The available customizable keycards, in ItemType order.
        let mut response =
            String::from("Please choose one of the following options as your second argument:");
        let mut types: Vec<i32> = ctx
            .session
            .inventories()
            .map(|inv| {
                inv.keycard_types()
                    .into_iter()
                    .filter(|&t| customizable(ctx, t))
                    .collect()
            })
            .unwrap_or_default();
        types.sort_unstable();
        for t in types {
            if let Some(name) = ctx.schema.enum_name("ItemType", i64::from(t)) {
                response.push(' ');
                response.push_str(name);
            }
        }
        response.push('.');
        return (false, response);
    };
    let t = targets::process(ctx, args, 0, false);
    let rest: Vec<String> = t.rest.unwrap_or_default();
    let details: Vec<String> = ctx
        .session
        .inventories()
        .and_then(|inv| inv.keycard_details(item_type))
        .unwrap_or_default()
        .to_vec();
    let specs: Vec<_> = details
        .iter()
        .filter_map(|d| crate::keycards::detail_spec(d.rsplit('.').next().unwrap_or(d)))
        .collect();
    // The usage lines of every customizable detail.
    let mut required = String::new();
    let mut total = 0;
    for spec in &specs {
        for u in spec.usage {
            required.push_str("\n- ");
            required.push_str(u);
            total += 1;
        }
    }
    // The C# bounds check is `newargs.Length + 1 < num` (one short is tolerated; the parse
    // then throws at the missing argument).
    if rest.len() + 1 < total {
        let name = ctx
            .schema
            .enum_name("ItemType", i64::from(item_type))
            .unwrap_or("?");
        return (false, format!("{name} requires: {required}"));
    }
    let mut options = crate::keycards::CardOptions::default();
    let mut offset = 0;
    for spec in &specs {
        let count = spec.usage.len();
        // newargs[num2 + 1 ..]: the first detail argument is rest[1].
        let slice: Vec<&str> = rest
            .iter()
            .skip(offset + 1)
            .take(count)
            .map(String::as_str)
            .collect();
        if slice.len() < count {
            return (
                false,
                format!(
                    "Arguments failed to parse at: {}.\nIndex was outside the bounds of the array.",
                    spec.name
                ),
            );
        }
        if let Err(e) = crate::keycards::parse_detail_arguments(spec.name, &slice, &mut options) {
            return (
                false,
                format!("Arguments failed to parse at: {}.\n{e}", spec.name),
            );
        }
        offset += count;
    }
    let (mut failures, mut done) = (0, 0);
    let mut last = String::new();
    for target in t.players {
        let name = ctx
            .schema
            .enum_name("ItemType", i64::from(item_type))
            .unwrap_or("?")
            .to_owned();
        let result = ctx.session.inventories_mut().and_then(|inv| {
            inv.give_card(
                target,
                item_type,
                &options,
                ctx.players,
                ctx.world,
                ctx.server,
                ctx.now,
            )
            .ok()
        });
        match result {
            Some(_) => {
                let text = format!(
                    "{} created {name} and gave it to {}.",
                    ctx.log_name(sender),
                    ctx.logged_name(target)
                );
                game_changing(ctx, &text);
                done += 1;
            }
            None => {
                failures += 1;
                last =
                    format!("Could not add {name}. Inventory is full or the item is not defined.");
            }
        }
    }
    if failures == 0 {
        (true, affected(done))
    } else {
        (
            true,
            format!("Failed to execute the command! Failures: {failures}\nLast error log:\n{last}"),
        )
    }
}

/// `KeyCommand` (`enkey`, hidden): the players' AES keys, only with `enable_crypto_debug`.
fn enkey(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    for perm in [
        perm::SERVER_CONSOLE_COMMANDS,
        perm::PERMISSIONS_MANAGEMENT,
        perm::PLAYER_SENSITIVE_DATA_ACCESS,
        perm::SERVER_CONFIGS,
    ] {
        if let Err(e) = ctx.check_permission(sender, perm) {
            return (false, e);
        }
    }
    if !ctx.info.crypto_debug {
        return (
            false,
            "This command is disabled on this server!\nDO NOT ENABLE IT if you don't know what you are doing!\nEnabling this command is a SECURITY RISK. This is meant only for debugging purposes!"
                .to_owned(),
        );
    }
    let (players, _) = self_or_targets(ctx, args, sender);
    if players.is_empty() {
        return (false, "No players specified!".to_owned());
    }
    let mut response = String::from("Encryption keys:\n");
    for target in players {
        let text = format!(
            "{} displayed encryption key of {}. THIS SHOULD NOT HAPPEN IF IT'S NOT A TEST! THIS IS A SECURITY RISK!",
            ctx.log_name(sender),
            ctx.logged_name(target)
        );
        game_changing(ctx, &text);
        // BitConverter.ToString: uppercase hex bytes joined with '-'.
        let key = match ctx.auth.encryption_key(target) {
            Some(key) => key
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<Vec<_>>()
                .join("-"),
            None => "(null)".to_owned(),
        };
        response.push_str(&format!("{}: {key}\n", ctx.logged_name(target)));
    }
    (true, response)
}

/// `ChangeNameCommand` (`setname`): sets or resets the display name.
fn set_name(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.is_empty() {
        return (
            false,
            "To execute this command provide at least 1 argument!\nUsage: setname [PlayerIDs/PlayerNames] [new name (optional)] "
                .to_owned(),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    if t.players.is_empty() {
        return (
            false,
            "Cannot find player(s) using the arguments provided!".to_owned(),
        );
    }
    // newargs == null (a single argument) resets; otherwise the words join with spaces.
    let text = t.rest.as_ref().map(|r| r.join(" "));
    let mut out = String::new();
    for target in t.players {
        let nick = ctx.player_nickname(target);
        let id = ctx.player_id(target).unwrap_or_default();
        match &text {
            None => {
                let log = format!(
                    "{} cleared nickname of player {id} ({nick}).",
                    ctx.log_name(sender)
                );
                game_changing(ctx, &log);
                out.push_str(&format!(
                    "Reset {}'s display name.\n",
                    ctx.logged_name(target)
                ));
                ctx.session
                    .set_display_name(target, None, ctx.players, ctx.world);
            }
            Some(text) => {
                let log = format!(
                    "{} set nickname of player {id} ({nick}) to \"{text}\".",
                    ctx.log_name(sender)
                );
                game_changing(ctx, &log);
                out.push_str(&format!(
                    "Set {}'s display name to: {text}\n",
                    ctx.logged_name(target)
                ));
                ctx.session
                    .set_display_name(target, Some(text), ctx.players, ctx.world);
            }
        }
    }
    (true, out.trim().to_owned())
}

/// `DisplayNameCommand` (`name`): the CombinedName of one or more players.
fn display_name(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.is_empty() {
        return (
            false,
            "To execute this command provide at least 1 argument!\nUsage: name [PlayerIDs/PlayerNames] "
                .to_owned(),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    if t.players.is_empty() {
        return (
            false,
            "Cannot find player! Try using the player ID!".to_owned(),
        );
    }
    if t.players.len() == 1 {
        return (
            true,
            format!(
                "Player {}'s name is: {}",
                args[0],
                ctx.session.combined_name(t.players[0])
            ),
        );
    }
    let mut out = String::from("Display names of specified players:\n");
    for target in t.players {
        // The C# Aggregate appends a stray quote after every name.
        out.push_str(&format!(" - {}\"", ctx.session.combined_name(target)));
    }
    (true, out)
}

/// `ChangeCustomPlayerInfoCommand` (`custominfo`): sets or resets the custom info string.
fn custom_info(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.is_empty() {
        return (
            false,
            "To execute this command provide at least 1 argument!\nUsage: custominfo [PlayerIDs/PlayerNames] [text (optional)] "
                .to_owned(),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    if t.players.is_empty() {
        return (
            false,
            "Cannot find player! Try using the player ID!".to_owned(),
        );
    }
    let text = t.rest.as_ref().map(|r| r.join(" "));
    let mut out = String::new();
    for target in t.players {
        let nick = ctx.player_nickname(target);
        let id = ctx.player_id(target).unwrap_or_default();
        match &text {
            None => {
                let log = format!(
                    "{} cleared custom info of player {id} ({nick}).",
                    ctx.log_name(sender)
                );
                game_changing(ctx, &log);
                out.push_str(&format!(
                    "Reset {}'s custom info.\n",
                    ctx.logged_name(target)
                ));
                ctx.session
                    .set_custom_info(target, None, ctx.players, ctx.world);
            }
            Some(text) => {
                let log = format!(
                    "{} set custom info of player {id} ({nick}) to \"{text}\".",
                    ctx.log_name(sender)
                );
                game_changing(ctx, &log);
                out.push_str(&format!(
                    "Set {}'s custom info to: {text}\n",
                    ctx.logged_name(target)
                ));
                ctx.session
                    .set_custom_info(target, Some(text), ctx.players, ctx.world);
            }
        }
    }
    (true, out.trim().to_owned())
}

/// `ScaleCommand` (`scalechange`): no permission check in the original. The scale arguments
/// are read from `arguments.ElementAt(1..3)`, so exactly one target argument works.
fn scale_change(args: &[&str], _sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if args.len() < 4 {
        // The C# returns true with this error text.
        return (true, "Please enter 4 arguments.".to_owned());
    }
    let t = targets::process(ctx, args, 0, false);
    if t.players.is_empty() {
        return (false, "No player(s) found".to_owned());
    }
    let mut scale = [0.0f32; 3];
    for (i, axis) in ["X", "Y", "Z"].into_iter().enumerate() {
        match args[i + 1].parse::<f32>() {
            Ok(v) => scale[i] = v,
            Err(_) => {
                return (
                    false,
                    format!("Unable to parse {} for {axis} scale", args[i + 1]),
                );
            }
        }
    }
    let total = t.players.len();
    let mut count = 0;
    for target in t.players {
        // Only IFpcRole players are scaled.
        if ctx
            .session
            .role(target)
            .is_some_and(|r| crate::roles::is_fpc(r.role))
        {
            ctx.session
                .set_scale(target, scale, ctx.players, ctx.server, ctx.now);
            count += 1;
        }
    }
    (
        true,
        format!(
            "Sucessfully scaled {count}/{total} player{}",
            if total > 1 { "s" } else { "" }
        ),
    )
}

/// `AddCandyCommand`, with the release build's normal candy kinds.
fn add_candy(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    use crate::scp330::{Candy, KIND};

    if let Err(e) = ctx.check_permission(sender, perm::GIVING_ITEMS) {
        return (false, e);
    }
    if args.len() < 2 {
        return not_enough("addcandy", 2);
    }
    let targets = targets::process(ctx, args, 0, false);
    let Some(kind) = targets.rest.as_ref().and_then(|rest| rest.first()) else {
        return (false, "Could not process provided arguments.".to_owned());
    };
    let Some(candy) = ctx
        .schema
        .enum_value(KIND, kind)
        .and_then(|id| u8::try_from(id).ok())
        .and_then(Candy::from_id)
    else {
        return (false, format!("{kind} isn't a valid candy type!"));
    };
    let mut done = 0;
    for conn in targets.players {
        if let Some(inv) = ctx.session.inventories_mut()
            && inv
                .grant_candy(conn, candy, ctx.players, ctx.world, ctx.server, ctx.now)
                .is_some()
        {
            let text = format!(
                "{} gave {candy:?} candy to {}.",
                ctx.log_name(sender),
                ctx.logged_name(conn)
            );
            game_changing(ctx, &text);
            done += 1;
        }
    }
    (true, affected(done))
}

/// `StripCommand`.
fn strip(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.is_empty() {
        return not_enough("strip", 1);
    }
    let t = targets::process(ctx, args, 0, false);
    let total = t.players.len();
    let (mut failures, mut done) = (0, 0);
    for target in t.players {
        if !ctx
            .session
            .strip(target, ctx.players, ctx.world, ctx.server, ctx.now)
        {
            failures += 1;
            continue;
        }
        let text = format!(
            "{} cleared {}'s inventory.",
            ctx.log_name(sender),
            ctx.logged_name(target)
        );
        game_changing(ctx, &text);
        done += 1;
    }
    let text = format!(
        "{} ran the STRIP command on {total} players.",
        ctx.log_name(sender)
    );
    game_changing(ctx, &text);
    if failures == 0 {
        (true, affected(done))
    } else {
        (
            true,
            format!(
                "Failed to execute the command! Failures: {failures}\nLast error log:\n inventories are not loaded"
            ),
        )
    }
}

/// `HealCommand`: `amount` HP up to `percentageCap` of the maximum, or full health for 0.
fn heal(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.is_empty() {
        return not_enough("heal", 1);
    }
    let t = targets::process(ctx, args, 0, false);
    let rest = t.rest.unwrap_or_default();
    let amount = rest
        .first()
        .and_then(|a| a.parse::<i32>().ok())
        .unwrap_or(0);
    let cap = rest
        .get(1)
        .and_then(|a| a.parse::<f32>().ok())
        .unwrap_or(1.0);
    let mut names = Vec::new();
    for target in t.players {
        let (players, server, now) = (&*ctx.players, &mut *ctx.server, ctx.now);
        if amount > 0 {
            ctx.session.add_health(
                target,
                amount.unsigned_abs() as f32,
                cap,
                players,
                server,
                now,
            );
        } else if let Some(max) = ctx.session.max_health(target) {
            ctx.session.set_health(target, max, players, server, now);
        }
        names.push(ctx.logged_name(target));
    }
    log_players(ctx, sender, "healed", &names);
    (true, affected(names.len()))
}

/// `SetHealthCommand`: the amount, or full health for 0 or less.
fn set_health(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.len() < 2 {
        return not_enough("hp", 2);
    }
    let t = targets::process(ctx, args, 0, false);
    let amount = t
        .rest
        .as_ref()
        .and_then(|r| r.first())
        .and_then(|a| a.parse::<i32>().ok())
        .unwrap_or(0);
    let mut names = Vec::new();
    for target in t.players {
        let value = if amount > 0 {
            Some(amount as f32)
        } else {
            ctx.session.max_health(target)
        };
        if let Some(value) = value {
            ctx.session
                .set_health(target, value, ctx.players, ctx.server, ctx.now);
        }
        names.push(ctx.logged_name(target));
    }
    if !names.is_empty() {
        let text = format!(
            "{} set health of player{}{} to {amount}.",
            ctx.log_name(sender),
            if names.len() == 1 { " " } else { "s " },
            names.join(", ")
        );
        game_changing(ctx, &text);
    }
    (true, affected(names.len()))
}

/// `PocketDimensionCommand`: the sender's own trip into the pocket dimension.
fn pocket_dimension(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if ctx.players.host().is_none() {
        return (false, "You are not connected to a local server.".to_owned());
    }
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if !ctx.session.round_started() {
        return (
            false,
            "Please start round before using this command.".to_owned(),
        );
    }
    let Sender::Player(conn) = sender else {
        return (false, "Only players can run this command.".to_owned());
    };
    let text = format!(
        "{} teleported to the Pocket Dimension.",
        ctx.log_name(sender)
    );
    game_changing(ctx, &text);
    ctx.session.set_effect(
        *conn,
        crate::effects::Effect::PocketCorroding,
        1,
        0.0,
        ctx.now,
        ctx.players,
        ctx.world,
        ctx.server,
    );
    (
        true,
        "You banished yourself to the Pocket Dimension!".to_owned(),
    )
}

/// The first `ItemType` number in a `1.2.3` list, when the schema defines it.
fn parse_item_type(ctx: &Ctx, text: &str) -> Option<i32> {
    let first = text.split('.').next().unwrap_or(text);
    let value = first.parse::<i32>().ok()?;
    ctx.schema
        .enum_name("ItemType", i64::from(value))
        .map(|_| value)
}

/// `ForceEquipCommand`: without an item it holsters, and holstering never counts as affected.
fn force_equip(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::GIVING_ITEMS) {
        return (false, e);
    }
    if args.is_empty() {
        return not_enough("forceequip", 1);
    }
    let t = targets::process(ctx, args, 0, false);
    let item = t
        .rest
        .as_ref()
        .and_then(|rest| rest.first())
        .and_then(|text| parse_item_type(ctx, text));
    let mut affected_players = 0;
    for target in t.players {
        let equipped = match item {
            None => {
                if ctx.session.inventory_current(target) == 0 {
                    false
                } else {
                    ctx.session.select_inventory_item(
                        target,
                        0,
                        ctx.players,
                        ctx.world,
                        ctx.server,
                        ctx.now,
                    );
                    false
                }
            }
            Some(item) => {
                let found = ctx
                    .session
                    .inventory_items(target)
                    .into_iter()
                    .find(|(_, item_type)| *item_type == item)
                    .map(|(serial, _)| serial);
                if let Some(serial) = found {
                    ctx.session.select_inventory_item(
                        target,
                        serial,
                        ctx.players,
                        ctx.world,
                        ctx.server,
                        ctx.now,
                    );
                    true
                } else {
                    false
                }
            }
        };
        if equipped {
            affected_players += 1;
        }
    }
    (true, affected(affected_players))
}

/// `RemoveItemCommand`: each listed `ItemType`, one per player, or an ammo drop's amount.
fn remove_item(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::GIVING_ITEMS) {
        return (false, e);
    }
    if args.len() < 2 {
        return not_enough("removeitem", 2);
    }
    let t = targets::process(ctx, args, 0, false);
    let Some(rest) = t.rest.as_ref().filter(|rest| !rest.is_empty()) else {
        return (false, "You must specify item(s) to give.".to_owned());
    };
    let items: Vec<i32> = rest
        .first()
        .map(|text| {
            text.split('.')
                .filter_map(|part| parse_item_type(ctx, part))
                .collect()
        })
        .unwrap_or_default();
    if items.is_empty() {
        return (false, "You didn't input any items.".to_owned());
    }
    let mut affected_players = 0;
    for target in t.players {
        for &item in &items {
            if ctx.session.remove_inventory_item(
                target,
                item,
                ctx.players,
                ctx.world,
                ctx.server,
                ctx.now,
            ) {
                let name = ctx
                    .schema
                    .enum_name("ItemType", i64::from(item))
                    .unwrap_or("None");
                let text = format!(
                    "{} removed item {name} from {}.",
                    ctx.log_name(sender),
                    ctx.logged_name(target)
                );
                game_changing(ctx, &text);
            }
        }
        affected_players += 1;
    }
    (true, affected(affected_players))
}

/// `PlayerInventoryCommand`: the item types of each target, by their `ItemType` names.
fn player_inventory(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.is_empty() {
        return not_enough("playerinventory", 1);
    }
    let t = targets::process(ctx, args, 0, false);
    if t.players.is_empty() {
        return (
            false,
            format!("Cannot find player with id or name: {}", args[0]),
        );
    }
    let mut out = String::new();
    for target in t.players {
        let name = ctx.logged_name(target);
        let text = format!(
            "{} displayed the inventory of player {name}.",
            ctx.log_name(sender)
        );
        ctx.server_log(Module::DataAccess, &text, LogType::RemoteAdminActivityMisc);
        out.push_str(&format!("Inventory of {name}:"));
        if let Some(inv) = ctx.session.inventories() {
            for (_, item) in inv.items(target) {
                let item_name = ctx
                    .schema
                    .enum_name("ItemType", i64::from(item))
                    .unwrap_or("None");
                out.push_str(&format!("\n - {item_name}"));
            }
        }
        out.push('\n');
    }
    (true, out.trim().to_owned())
}

/// `PocketDimensionDebug`: an unrecognized option falls through to the toggle.
fn pocket_dimension_debug(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ROUND_EVENTS) {
        return (false, e);
    }
    if let Some(arg) = args.first() {
        match arg.to_lowercase().as_str() {
            "1" | "true" | "enable" | "on" => {
                ctx.session.set_pocket_dimension_debug(true);
                return (true, "Pocket Dimension debug set to enabled!".to_owned());
            }
            "0" | "false" | "disable" | "off" => {
                ctx.session.set_pocket_dimension_debug(false);
                return (true, "Pocket Dimension debug set to disabled!".to_owned());
            }
            _ => {}
        }
    }
    let debug = ctx.session.toggle_pocket_dimension_debug();
    (
        true,
        format!(
            "Pocket Dimension debug is now {}",
            if debug { "enabled!" } else { "disabled!" }
        ),
    )
}

/// The mask `ExecuteAsCommand` ANDs into the target's permissions. A player sender is limited
/// to its own permissions; every other sender uses `ServerStatic.PermissionsHandler.FullPerm`.
fn execute_as_mask(sender: &Sender, ctx: &Ctx) -> u64 {
    match sender {
        Sender::Player(_) => ctx.permissions(sender),
        Sender::Console | Sender::Query(_) => ctx.data.permissions.full_perm(),
    }
}

/// `ExecuteAsCommand`: runs the rest of the line as the target player, whose permissions are
/// cut down to the sender's for the duration of the command.
fn execute_as(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::EXECUTE_AS) {
        return (false, e);
    }
    if args.is_empty() {
        return (
            false,
            format!(
                "You must specify the players and the command to run!
Usage: executeas {}",
                def_of("executeas").display_usage()
            ),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    let text = t.rest.map(|rest| rest.join(" ")).unwrap_or_default();
    let mask = execute_as_mask(sender, ctx);
    let mut affected_players = 0;
    for target in t.players {
        let old = ctx.roles.get(target).and_then(|p| p.permission_mask);
        let text_log = format!(
            "{} executed the command {text} as {}",
            ctx.log_name(sender),
            ctx.logged_name(target)
        );
        ctx.server_log(
            Module::Administrative,
            &text_log,
            LogType::RemoteAdminActivityMisc,
        );
        if let Some(p) = ctx.roles.get_mut(target) {
            p.permission_mask = Some(old.unwrap_or(u64::MAX) & mask);
        }
        crate::admin::execute_command(ctx, &Sender::Player(target), &text);
        if let Some(p) = ctx.roles.get_mut(target) {
            p.permission_mask = old;
        }
        affected_players += 1;
    }
    (true, affected(affected_players))
}

/// `EffectCommand`: the name is the effect's GameObject name prefix.
fn effect(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::EFFECTS) {
        return (false, e);
    }
    if args.len() < 4 {
        return not_enough("effect", 4);
    }
    let Ok(intensity) = args[1].parse::<u8>() else {
        return (
            false,
            format!(
                "Effect intensity must be a byte value between 0-255.
Usage: effect {}'",
                def_of("effect").display_usage()
            ),
        );
    };
    let Some(duration) = crate::admin::text::parse_float(args[2]) else {
        return (
            false,
            format!(
                "Effect duration must be a valid float value.
Usage: effect {}'",
                def_of("effect").display_usage()
            ),
        );
    };
    let t = targets::process(ctx, args, 3, false);
    if t.players.is_empty() {
        return (
            false,
            "Couldn't find any player(s) using the specified arguments.".to_owned(),
        );
    }
    let name = args[0];
    let Some(effect) = crate::effects::by_name(name) else {
        return (true, affected(0));
    };
    let mut applied = 0;
    for target in t.players {
        ctx.session.set_effect(
            target,
            effect,
            intensity,
            duration,
            ctx.now,
            ctx.players,
            ctx.world,
            ctx.server,
        );
        let text = format!(
            "{} applied a status effect {name} for player {}. Intensity: {intensity} - Duration: {}.",
            ctx.log_name(sender),
            ctx.logged_name(target),
            crate::admin::text::format_float(duration)
        );
        game_changing(ctx, &text);
        applied += 1;
    }
    (true, affected(applied))
}

/// `ClearEffectsCommand`: every effect's intensity goes to 0.
fn clear_effects(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::EFFECTS) {
        return (false, e);
    }
    if args.is_empty() {
        return (
            false,
            "To execute this command provide at least 1 arguments!
Usage: cleareffects %player%"
                .to_owned(),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    let mut cleared = 0;
    for target in t.players {
        ctx.session.clear_effects(target, ctx.players, ctx.world);
        let text = format!(
            "{} clear all effects for player {}.",
            ctx.log_name(sender),
            ctx.logged_name(target)
        );
        game_changing(ctx, &text);
        cleared += 1;
    }
    (true, affected(cleared))
}

/// `DangerCommand`: prints active `Scp1853` danger stacks and stat multiplier.
fn danger(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::EFFECTS) {
        return (false, e);
    }
    if args.is_empty() {
        return not_enough("danger", 1);
    }
    let t = targets::process(ctx, args, 0, false);
    if t.players.len() != 1 {
        return (
            false,
            "This commands requires you to specify exactly one specific player!".to_owned(),
        );
    }
    let target = t.players[0];
    let display_name = ctx.player_nickname(target);
    let Some(info) = ctx.session.danger_info(target, &display_name, ctx.now) else {
        return (
            false,
            "The specified player does not have SCP-1853 active.".to_owned(),
        );
    };
    let text = format!(
        "{} requested the SCP-1853 danger information of {}.",
        ctx.log_name(sender),
        ctx.logged_name(target)
    );
    ctx.server_log(
        Module::Administrative,
        &text,
        LogType::RemoteAdminActivityMisc,
    );
    (true, info)
}

/// `ForceAttachmentsCommand`: inspects or forces an attachment code on the held firearm.
fn force_attachments(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    let Sender::Player(conn) = sender else {
        return (false, "Only players can run this command.".to_owned());
    };
    let (ok, response, changed) = ctx.session.force_attachments(*conn, args);
    if let Some((parsed, validated, item_type)) = changed {
        let _ = ctx
            .session
            .process_firearms(ctx.players, ctx.world, ctx.server, ctx.now);
        let item_name = ctx
            .schema
            .enum_name("ItemType", i64::from(item_type))
            .unwrap_or("?");
        let validated_note = if validated == parsed {
            String::new()
        } else {
            format!("(validated: {validated})")
        };
        let text = format!(
            "{} forced attachments code {parsed} {validated_note} for weapon {item_name}.",
            ctx.log_name(sender)
        );
        game_changing(ctx, &text);
    }
    (ok, response)
}

/// `SetMaxHealthCommand`: a negative amount restores the role's own maximum.
fn set_max_health(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.len() < 2 {
        return not_enough("maxhp", 2);
    }
    let t = targets::process(ctx, args, 0, false);
    let amount = t
        .rest
        .as_ref()
        .and_then(|r| r.first())
        .and_then(|a| a.parse::<f32>().ok())
        .unwrap_or(0.0);
    let mut names = Vec::new();
    for target in t.players {
        let value = if amount < 0.0 {
            let Some(max) = ctx.session.role_max_health(target) else {
                continue;
            };
            max
        } else {
            amount
        };
        if ctx
            .session
            .set_max_health(target, value, ctx.players, ctx.server, ctx.now)
        {
            names.push(ctx.logged_name(target));
        }
    }
    if !names.is_empty() {
        let text = format!(
            "{} set maximum health of player{}{} to {}.",
            ctx.log_name(sender),
            if names.len() == 1 { " " } else { "s " },
            names.join(", "),
            crate::admin::text::format_float(amount)
        );
        game_changing(ctx, &text);
    }
    (true, affected(names.len()))
}

/// `KillCommand`.
fn kill(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.is_empty() {
        // `$"... {Usage}"` prints the array's type name.
        return (
            false,
            "To execute this command provide at least 1 argument!\nUsage: kill System.String[]"
                .to_owned(),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    let mut names = Vec::new();
    for target in t.players {
        if ctx
            .session
            .admin_kill(target, ctx.players, ctx.world, ctx.server, ctx.now)
        {
            names.push(ctx.logged_name(target));
        }
    }
    log_players(ctx, sender, "administratively killed", &names);
    (true, affected(names.len()))
}

/// `Scp079CommandBase.Execute`: the value is the last argument, the players come first.
fn scp079_experience(
    args: &[&str],
    sender: &Sender,
    ctx: &mut Ctx,
    command: &str,
    set: bool,
) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.len() < 2 {
        return not_enough(command, 2);
    }
    let Ok(value) = args[args.len() - 1].parse::<u32>() else {
        return (
            false,
            format!(
                "Value argument must be a valid number.\nUsage: {command} {}",
                def_of(command).display_usage()
            ),
        );
    };
    let t = targets::process(ctx, args, 0, false);
    let mut names = Vec::new();
    for target in t.players {
        if ctx.session.scp079_set_experience(
            target,
            value as i32,
            set,
            ctx.players,
            ctx.world,
            ctx.server,
            ctx.now,
        ) {
            names.push(ctx.logged_name(target));
        }
    }
    if !names.is_empty() {
        let text = format!(
            "{} used \"{} ({value})\" command on player{}{}.",
            ctx.log_name(sender),
            command,
            if names.len() == 1 { " " } else { "s " },
            names.join(", ")
        );
        game_changing(ctx, &text);
    }
    (true, affected(names.len()))
}

/// `AddExperienceCommand`: grants experience with the admin-command reason.
fn add_experience(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    scp079_experience(args, sender, ctx, "addexperience", false)
}

/// `SetExperienceCommand`: sets the total experience.
fn set_experience(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    scp079_experience(args, sender, ctx, "setexperience", true)
}

/// `SetLevelCommand`: sets the total experience to the level's absolute threshold.
fn set_level(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.len() < 2 {
        return not_enough("setlevel", 2);
    }
    let Ok(value) = args[args.len() - 1].parse::<u32>() else {
        return (
            false,
            format!(
                "Value argument must be a valid number.
Usage: setlevel {}",
                def_of("setlevel").display_usage()
            ),
        );
    };
    let level = value as i32;
    // `SetLevelCommand.OnExecute`: levels start at 1; the index is the level minus two.
    let logged = level - 2;
    let thresholds = ctx.session.scp079_absolute_thresholds().unwrap_or_default();
    let exp = if level <= 1 || thresholds.is_empty() {
        0
    } else {
        thresholds[(level - 2).clamp(0, thresholds.len() as i32 - 1) as usize]
    };
    let t = targets::process(ctx, args, 0, false);
    let mut names = Vec::new();
    for target in t.players {
        if ctx.session.scp079_set_experience(
            target,
            exp,
            true,
            ctx.players,
            ctx.world,
            ctx.server,
            ctx.now,
        ) {
            names.push(ctx.logged_name(target));
        }
    }
    if !names.is_empty() {
        let text = format!(
            "{} used \"setlevel ({logged})\" command on player{}{}.",
            ctx.log_name(sender),
            if names.len() == 1 { " " } else { "s " },
            names.join(", ")
        );
        game_changing(ctx, &text);
    }
    (true, affected(names.len()))
}

/// `Scp1509ReceivedStatusCommand`: a hidden console dump of `Scp1509Item.ResurrectStatuses`.
/// The Rust copy of that dictionary is `Scp1509s::instances` (`Instance::can_resurrect`).
fn scp1509_received_status(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    let mut statuses = Vec::new();
    if let Some(inventories) = ctx.session.inventories() {
        statuses.extend(
            inventories
                .scp1509s
                .instances
                .iter()
                .map(|(&serial, instance)| (serial, instance.can_resurrect)),
        );
    }
    statuses.sort_unstable_by_key(|&(serial, _)| serial);
    let mut response = String::from("[1509] Start\n");
    for (serial, can_resurrect) in statuses {
        response.push_str(&format!(
            "{serial}:{}\n",
            if can_resurrect { "True" } else { "False" }
        ));
    }
    response.push_str("[1509] End\n");
    (true, response)
}

/// `DisarmCommand`: force custody with the admin sentinel (disarmer net id 0).
fn disarm(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.is_empty() {
        return (
            false,
            "To execute this command provide at least 1 argument!\nUsage: disarm [PlayerIDs/PlayerNames] "
                .to_owned(),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    let mut names = Vec::new();
    for target in t.players {
        ctx.session
            .admin_disarm(target, ctx.players, ctx.world, ctx.server, ctx.now);
        names.push(ctx.logged_name(target));
    }
    // "{sender} administratively disarmed {names}." (no "players" word).
    let text = format!(
        "{} administratively disarmed {}.",
        ctx.log_name(sender),
        names.join(", ")
    );
    game_changing(ctx, &text);
    (true, affected(names.len()))
}

/// `ReleaseCommand`: `SetDisarmedStatus(null)` only; items are not returned.
fn release(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.is_empty() {
        return (
            false,
            "To execute this command provide at least 1 argument!\nUsage: release [PlayerIDs/PlayerNames] "
                .to_owned(),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    let mut names = Vec::new();
    for target in t.players {
        ctx.session
            .admin_release(target, ctx.players, ctx.server, ctx.now);
        names.push(ctx.logged_name(target));
    }
    let text = format!(
        "{} administratively released {}.",
        ctx.log_name(sender),
        names.join(", ")
    );
    game_changing(ctx, &text);
    (true, affected(names.len()))
}

/// `Misc.CommandOperationMode`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Enable,
    Disable,
    Toggle,
}

/// `Misc.TryCommandModeFromArgs`: `Err` carries the invalid option.
fn command_mode(args: Option<&[String]>) -> Result<Mode, String> {
    let Some(first) = args.and_then(|a| a.first()) else {
        return Ok(Mode::Toggle);
    };
    match first.to_lowercase().as_str() {
        "1" | "true" | "enable" | "on" => Ok(Mode::Enable),
        "0" | "false" | "disable" | "off" => Ok(Mode::Disable),
        _ => Err(first.clone()),
    }
}

/// The god, bypass and overwatch commands target the sender when a player runs them with no
/// argument or with one argument that has no `.` or `@` (which then is not read as a mode:
/// the mode stays a toggle, as in C#).
fn self_or_targets(
    ctx: &Ctx,
    args: &[&str],
    sender: &Sender,
) -> (Vec<ConnectionId>, Option<Vec<String>>) {
    if let Sender::Player(conn) = *sender
        && (args.is_empty()
            || (args.len() == 1 && !args[0].contains('.') && !args[0].contains('@')))
    {
        return (vec![conn], None);
    }
    let t = targets::process(ctx, args, 0, false);
    (t.players, t.rest)
}

fn invalid_option(option: &str) -> Outcome {
    (
        false,
        format!(
            "Invalid option {option} - leave null for toggle or use 1/0, true/false, enable/disable or on/off."
        ),
    )
}

/// What the flag commands share: the mode, the per-player change and the log lines.
struct FlagCommand {
    /// "god mode", "noclip", "bypass mode", "overwatch mode".
    label: &'static str,
    get: fn(&Ctx, ConnectionId) -> bool,
    set: fn(&mut Ctx, ConnectionId, bool),
    /// The toggle log says "enabled" when this is true after the change (`NoclipCommand`
    /// checks the bypass flag here, a slip kept from the C#).
    toggle_logged_on: fn(&Ctx, ConnectionId) -> bool,
}

fn run_flag_command(
    cmd: &FlagCommand,
    players: Vec<ConnectionId>,
    rest: Option<Vec<String>>,
    sender: &Sender,
    ctx: &mut Ctx,
    skip: impl Fn(&Ctx, ConnectionId) -> bool,
) -> Outcome {
    let mode = match command_mode(rest.as_deref()) {
        Ok(m) => m,
        Err(option) => return invalid_option(&option),
    };
    let mut names = Vec::new();
    let mut count = 0;
    for target in players {
        if skip(ctx, target) {
            continue;
        }
        let on = (cmd.get)(ctx, target);
        match mode {
            Mode::Enable | Mode::Disable => {
                let want = mode == Mode::Enable;
                if on == want {
                    continue;
                }
                (cmd.set)(ctx, target, want);
                names.push(ctx.logged_name(target));
            }
            Mode::Toggle => {
                (cmd.set)(ctx, target, !on);
                let verb = if (cmd.toggle_logged_on)(ctx, target) {
                    "enabled"
                } else {
                    "disabled"
                };
                let text = format!(
                    "{} {verb} {} for player {} using {} toggle command.",
                    ctx.log_name(sender),
                    cmd.label,
                    ctx.logged_name(target),
                    cmd.label
                );
                game_changing(ctx, &text);
            }
        }
        count += 1;
    }
    if count > 0 && mode != Mode::Toggle {
        let verb = if mode == Mode::Enable {
            "enabled"
        } else {
            "disabled"
        };
        let text = format!(
            "{} {verb} {} for player{}{}.",
            ctx.log_name(sender),
            cmd.label,
            if count == 1 { " " } else { "s " },
            names.join(", ")
        );
        game_changing(ctx, &text);
    }
    (true, affected(count))
}

fn admin_flag_of(ctx: &Ctx, conn: ConnectionId, flag: u8) -> bool {
    ctx.session.has_admin_flag(conn, flag)
}

fn set_admin_flag(ctx: &mut Ctx, conn: ConnectionId, flag: u8, on: bool) {
    ctx.session
        .set_admin_flag(conn, flag, on, ctx.players, ctx.server, ctx.now);
}

const GOD: FlagCommand = FlagCommand {
    label: "god mode",
    get: |ctx, c| admin_flag_of(ctx, c, admin_flag::GOD_MODE),
    set: |ctx, c, on| set_admin_flag(ctx, c, admin_flag::GOD_MODE, on),
    toggle_logged_on: |ctx, c| admin_flag_of(ctx, c, admin_flag::GOD_MODE),
};

const BYPASS: FlagCommand = FlagCommand {
    label: "bypass mode",
    get: |ctx, c| admin_flag_of(ctx, c, admin_flag::BYPASS_MODE),
    set: |ctx, c, on| set_admin_flag(ctx, c, admin_flag::BYPASS_MODE, on),
    toggle_logged_on: |ctx, c| admin_flag_of(ctx, c, admin_flag::BYPASS_MODE),
};

/// `FpcNoclip.PermitPlayer` / `UnpermitPlayer`.
fn set_noclip_permitted(ctx: &mut Ctx, conn: ConnectionId, on: bool) {
    ctx.session.set_noclip_permitted(conn, on);
    if on {
        ctx.game_console(conn, "Noclip is now permitted.", "green");
    } else {
        set_admin_flag(ctx, conn, admin_flag::NOCLIP, false);
        ctx.game_console(conn, "Noclip permission revoked.", "yellow");
    }
}

const NOCLIP: FlagCommand = FlagCommand {
    label: "noclip",
    get: |ctx, c| ctx.session.noclip_permitted(c),
    set: set_noclip_permitted,
    toggle_logged_on: |ctx, c| admin_flag_of(ctx, c, admin_flag::BYPASS_MODE),
};

fn is_overwatch(ctx: &Ctx, conn: ConnectionId) -> bool {
    ctx.session
        .role(conn)
        .is_some_and(|r| r.role == role::OVERWATCH)
}

/// `ServerRoles.IsInOverwatch` setter: Overwatch or Spectator.
fn set_overwatch(ctx: &mut Ctx, conn: ConnectionId, on: bool) {
    if on != is_overwatch(ctx, conn) {
        set_role(
            ctx,
            conn,
            if on { role::OVERWATCH } else { role::SPECTATOR },
            if on { "overwatch_on" } else { "overwatch_off" },
        );
    }
}

const OVERWATCH: FlagCommand = FlagCommand {
    label: "overwatch mode",
    get: is_overwatch,
    set: set_overwatch,
    toggle_logged_on: is_overwatch,
};

/// `GodCommand`.
fn god(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    let (players, rest) = self_or_targets(ctx, args, sender);
    run_flag_command(&GOD, players, rest, sender, ctx, |_, _| false)
}

/// `BypassCommand`.
fn bypass(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    let (players, rest) = self_or_targets(ctx, args, sender);
    run_flag_command(&BYPASS, players, rest, sender, ctx, |_, _| false)
}

/// `NoclipCommand`: permits noclip; the player then toggles it with its noclip key
/// (`FpcNoclipToggleMessage`).
fn noclip(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::NOCLIP) {
        return (false, e);
    }
    if matches!(sender, Sender::Player(_))
        && args.len() == 1
        && !args[0].contains('.')
        && !args[0].contains('@')
    {
        // The C# writes the option into an empty array here and throws.
        return (
            false,
            "Command execution failed! Error: System.IndexOutOfRangeException: Index was outside the bounds of the array.".to_owned(),
        );
    }
    let (players, rest) = self_or_targets(ctx, args, sender);
    run_flag_command(&NOCLIP, players, rest, sender, ctx, |_, _| false)
}

/// `OverwatchCommand` (Remote Admin). Players with the bypass-bans flag are skipped unless
/// the sender may manage permissions; that flag comes from the badge token, which is not
/// ported.
fn overwatch(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::OVERWATCH) {
        return (false, e);
    }
    if !matches!(sender, Sender::Player(_)) {
        // `(PlayerCommandSender)sender` throws for the console.
        return (
            false,
            "Command execution failed! Error: System.InvalidCastException: Specified cast is not valid.".to_owned(),
        );
    }
    let (players, rest) = self_or_targets(ctx, args, sender);
    run_flag_command(&OVERWATCH, players, rest, sender, ctx, |_, _| false)
}

fn dot_overwatch_subcommands() -> Registry {
    Registry::of([
        CommandDef::new("disable", "Disables overwatch.", |_, s, ctx| {
            set_own_overwatch(s, ctx, Some(false))
        })
        .aliases(&["off", "false", "0"]),
        CommandDef::new("enable", "Enables overwatch.", |_, s, ctx| {
            set_own_overwatch(s, ctx, Some(true))
        })
        .aliases(&["on", "true", "1"]),
    ])
}

/// `Dot.OverwatchCommand.SetOverwatchStatus`: `None` toggles.
fn set_own_overwatch(sender: &Sender, ctx: &mut Ctx, status: Option<bool>) -> Outcome {
    let Sender::Player(conn) = *sender else {
        return (false, "You must be in-game to use this command!".to_owned());
    };
    let on = is_overwatch(ctx, conn);
    let want = status.unwrap_or(!on);
    if !want {
        if !on {
            return (true, "Overwatch mode is already disabled.".to_owned());
        }
        set_overwatch(ctx, conn, false);
        return (true, "Overwatch mode has been disabled.".to_owned());
    }
    if on {
        return (true, "Overwatch mode is already enabled.".to_owned());
    }
    if let Err(e) = ctx.check_permission(sender, perm::OVERWATCH) {
        return (false, e);
    }
    set_overwatch(ctx, conn, true);
    (true, "Overwatch mode has been enabled.".to_owned())
}

/// `Dot.OverwatchCommand` (the `.overwatch` game console command).
fn dot_overwatch(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    dot_overwatch_subcommands().execute_parent(args, sender, ctx, |args, sender, ctx| {
        if args.is_empty() {
            set_own_overwatch(sender, ctx, None)
        } else {
            (false, "SYNTAX: overwatch [enable/disable]".to_owned())
        }
    })
}

/// The checks `BringCommand` and `GotoCommand` start with; the sender's connection.
fn alive_sender(
    name: &str,
    args: &[&str],
    sender: &Sender,
    ctx: &Ctx,
) -> Result<ConnectionId, Outcome> {
    ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT)
        .map_err(|e| (false, e))?;
    let Sender::Player(conn) = *sender else {
        return Err((false, "You must be in-game to use this command!".to_owned()));
    };
    if args.is_empty() {
        return Err(not_enough(name, 1));
    }
    if !ctx.session.role(conn).is_some_and(|r| r.is_alive()) {
        return Err((false, "Command disabled when you are not alive!".to_owned()));
    }
    Ok(conn)
}

/// `BringCommand`.
fn bring(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    let me = match alive_sender("bring", args, sender, ctx) {
        Ok(c) => c,
        Err(o) => return o,
    };
    let Some(position) = ctx.session.role(me).map(|r| r.position) else {
        return (true, affected(0));
    };
    let t = targets::process(ctx, args, 0, false);
    let mut names = Vec::new();
    for target in t.players {
        if ctx.session.role(target).is_some_and(|r| r.is_alive())
            && ctx.session.teleport(target, position, ctx.server, ctx.now)
        {
            names.push(ctx.logged_name(target));
        }
    }
    log_players(ctx, sender, "brought", &names);
    (true, affected(names.len()))
}

/// `GotoCommand`.
fn goto(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    let me = match alive_sender("goto", args, sender, ctx) {
        Ok(c) => c,
        Err(o) => return o,
    };
    let t = targets::process(ctx, args, 0, false);
    let [target] = t.players[..] else {
        return (
            false,
            "This commands you to specify exactly one specific player!".to_owned(),
        );
    };
    let position = ctx
        .session
        .role(target)
        .map(|r| r.position)
        .unwrap_or_default();
    if ctx.session.teleport(me, position, ctx.server, ctx.now) {
        let text = format!(
            "{} teleported themself to player {}.",
            ctx.log_name(sender),
            ctx.logged_name(target)
        );
        game_changing(ctx, &text);
        return (true, "Done!".to_owned());
    }
    (
        false,
        "Your current role does not support this operation.".to_owned(),
    )
}

/// `MapGeneration.RoomName` values, in enum order.
pub(crate) const ROOM_NAMES: [&str; 42] = [
    "Unnamed",
    "LczClassDSpawn",
    "LczComputerRoom",
    "LczCheckpointA",
    "LczCheckpointB",
    "LczToilets",
    "LczArmory",
    "Lcz173",
    "LczGlassroom",
    "Lcz330",
    "Lcz914",
    "LczGreenhouse",
    "LczAirlock",
    "HczCheckpointToEntranceZone",
    "HczCheckpointA",
    "HczCheckpointB",
    "HczWarhead",
    "Hcz049",
    "Hcz079",
    "Hcz096",
    "Hcz106",
    "Hcz939",
    "HczMicroHID",
    "HczArmory",
    "HczServers",
    "HczTesla",
    "EzCollapsedTunnel",
    "EzGateA",
    "EzGateB",
    "EzRedroom",
    "EzEvacShelter",
    "EzIntercom",
    "EzOfficeStoried",
    "EzOfficeLarge",
    "EzOfficeSmall",
    "Outside",
    "Pocket",
    "HczTestroom",
    "Hcz127",
    "HczAcroamaticAbatement",
    "HczWaysideIncinerator",
    "HczRampTunnel",
];

/// A `RoomName` value's enum name (`RoomIdentifier.Name.ToString`).
pub(crate) fn room_name_text(name: i32) -> &'static str {
    usize::try_from(name)
        .ok()
        .and_then(|i| ROOM_NAMES.get(i).copied())
        .unwrap_or("Unnamed")
}

/// `MapGeneration.RoomName.Unnamed`.
pub(crate) mod room_name {
    pub const UNNAMED: i32 = 0;
}

/// `Enum.TryParse<RoomName>`: a name (ignoring case) or a number.
fn parse_room_name(text: &str) -> Option<i32> {
    if let Ok(value) = text.parse::<i32>() {
        return Some(value);
    }
    ROOM_NAMES
        .iter()
        .position(|name| name.eq_ignore_ascii_case(text))
        .map(|i| i as i32)
}

/// `RoomTPCommand`: teleports the sender to a room, at its door when it has one.
fn room_tp(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    let Sender::Player(conn) = sender else {
        return (false, "Only players can run this command.".to_owned());
    };
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.is_empty() {
        return not_enough("roomtp", 1);
    }
    let Some(name) = parse_room_name(args[0]).filter(|name| *name != 0) else {
        return (false, "Room not defined.".to_owned());
    };
    let doors = ctx.doors.ra_doors(ctx.world);
    let mut positions = Vec::new();
    for room in ctx.session.rooms_named(name) {
        let Some(position) = ctx.session.room_position(room) else {
            continue;
        };
        match doors.iter().find(|door| door.room == Some(room)) {
            Some(door) => {
                let (mut x, mut z) = (
                    position[0] - door.position[0],
                    position[2] - door.position[2],
                );
                let length = (x * x + z * z).sqrt();
                if length > 0.0 {
                    x /= length;
                    z /= length;
                }
                positions.push([
                    door.position[0] + x,
                    door.position[1] + 1.0,
                    door.position[2] + z,
                ]);
            }
            None => positions.push([position[0], position[1] + 1.0, position[2]]),
        }
    }
    let Some(&position) = positions.first() else {
        return (false, "Room couldn't be found.".to_owned());
    };
    if !ctx.session.teleport(*conn, position, ctx.server, ctx.now) {
        return (
            false,
            "Your current character role does not support this operation.".to_owned(),
        );
    }
    let text = format!(
        "{} teleported themself to room {}.",
        ctx.log_name(sender),
        args[0]
    );
    game_changing(ctx, &text);
    (true, "You have been teleported.".to_owned())
}

/// `LineCommand`: the drawable-line debugging subcommands.
fn line(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    line_subcommands().execute_parent(args, sender, ctx, |_, _, _| {
        (
            false,
            format!(
                "Unknown subcommand.\nUsage: line {}.",
                def_of("line").display_usage()
            ),
        )
    })
}

fn line_subcommands() -> Registry {
    Registry::of([
        CommandDef::new(
            "setduration",
            "Overrides the duration of any new lines to the specified value.",
            line_setduration,
        )
        .aliases(&["setdur", "duration", "dur", "d"]),
        CommandDef::new(
            "help",
            "Displays the information/introduction guide on drawable lines.",
            line_help,
        )
        .aliases(&["h"]),
        CommandDef::new(
            "test",
            "Creates a new line directly in front of the player.",
            line_test,
        )
        .aliases(&["t"]),
        CommandDef::new(
            "toggle",
            "Toggles whether the line system can generate new instances.",
            line_toggle,
        )
        .aliases(&["tg"]),
    ])
}

/// `LineToggleCommand`: flips `DrawableLines.IsDebugModeEnabled`.
fn line_toggle(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    let enabled = !ctx.session.drawable_lines.debug_enabled;
    ctx.session.drawable_lines.debug_enabled = enabled;
    let state = if enabled {
        "<color=green>enabled</color>"
    } else {
        "<color=red>disabled</color>"
    };
    (
        true,
        format!("<color=white>The drawable line system is now <b>{state}</b>.</color>"),
    )
}

/// `LineDurationCommand`: `DurationOverride`; a non-number or a non-positive value resets it.
fn line_setduration(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PERMISSIONS_MANAGEMENT) {
        return (false, e);
    }
    // `float.TryParse` accepts NaN and Infinity; `result <= 0f` is false for NaN, so NaN
    // becomes the override and prints as `NaN` under `F2` (`LineDurationCommand`).
    let value = args.first().and_then(|a| parse_float_any(a));
    match value {
        Some(value) if value.is_nan() || value > 0.0 => {
            ctx.session.drawable_lines.duration_override = Some(value);
            (
                true,
                format!(
                    "<color=white>The drawable line system now has a default duration of <b>{}s</b>.</color>",
                    format_float_fixed(value, 2)
                ),
            )
        }
        _ => {
            if ctx
                .session
                .drawable_lines
                .duration_override
                .take()
                .is_some()
            {
                (true, "Duration override value has been reset.".to_owned())
            } else {
                (false, "You must specify a valid duration!".to_owned())
            }
        }
    }
}

/// `LineTestCommand`: a random polyline in front of the sender, sent when debug mode is on.
fn line_test(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    let Sender::Player(conn) = sender else {
        return (
            false,
            "You must be a player in order to execute this command.".to_owned(),
        );
    };
    let Some(camera) = ctx.session.camera_of(*conn) else {
        return (
            false,
            "You must be a player in order to execute this command.".to_owned(),
        );
    };
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let count = rng.gen_range(3..7);
    let forward = camera.forward();
    let right = camera.right();
    let up = camera.up();
    let mut distance = |allow_negative: bool| {
        let negative = allow_negative && rng.gen_range(0..2) == 0;
        let value = rng.gen_range(0.85f32..2.0);
        if negative { -value } else { value }
    };
    let mut positions = Vec::with_capacity(count);
    let mut position = camera.position;
    for i in 0..count {
        match i {
            0 => {}
            1 => {
                let d = distance(false);
                position = std::array::from_fn(|k| position[k] + forward[k] * d);
            }
            _ => {
                let f = distance(false);
                let u = distance(true);
                let r = distance(true);
                position = std::array::from_fn(|k| {
                    position[k] + forward[k] * f + up[k] * u + right[k] * r
                });
            }
        }
        positions.push(position);
    }
    let ready: Vec<ConnectionId> = ctx
        .join_order
        .iter()
        .copied()
        .filter(|&c| ctx.server.is_ready(c))
        .collect();
    ctx.session
        .drawable_lines
        .generate_line(ctx.server, ready, Some(6.5), &positions, ctx.now);
    let first = positions[0];
    let last = positions[count - 1];
    (
        true,
        // Unity's `Vector3.ToString()` uses `F2`, not one decimal (`LineTestCommand`).
        format!(
            "Drawn a line between ({}, {}, {}) and ({}, {}, {}), with {} segments.",
            format_float_fixed(first[0], 2),
            format_float_fixed(first[1], 2),
            format_float_fixed(first[2], 2),
            format_float_fixed(last[0], 2),
            format_float_fixed(last[1], 2),
            format_float_fixed(last[2], 2),
            count - 1
        ),
    )
}

/// `LineHelpCommand`: the in-game guide.
fn line_help(_: &[&str], _: &Sender, _: &mut Ctx) -> Outcome {
    let lines = [
        "<color=#5399FA>Welcome to the Drawable Lines system.</color>",
        "",
        "<b><color=#5399FA>Here is an overview of each possible subcommand:</color></b>",
        "\t<color=#e9d2f4>-</color> <color=#f3d34a>Toggle</color> <color=#e9d2f4>—</color> <color=#f3d34a>\"Enables or disables the line system. Server and clients may toggle this setting independently.\"</color>",
        "\t<color=#e9d2f4>-</color> <color=#f3d34a>Duration</color> <color=#e9d2f4>—</color> <color=#f3d34a>\"Forces the duration of all new lines to a new specific value. Input a non-value like a word or symbol to reset.\"</color>",
        "\t<color=#e9d2f4>-</color> <color=#f3d34a>Test</color> <color=#e9d2f4>—</color> <color=#f3d34a>\"Creates a new test line. Depending on which console it was sent through, may originate from the client or server.\"</color>",
        "\t<color=#e9d2f4>-</color> <color=#f3d34a>Help</color> <color=#e9d2f4>—</color> <color=#f3d34a>\"Displays the information/introduction guide on drawable lines.\"</color>",
        "",
        "<b><color=#5399FA>F.A.Q:</color></b>",
        "<color=#e5625e>Q: What do the line colors indicate?</color>",
        "<color=#39cc74>A: The colors are selected arbitrarily by the developer making them. However, by default, server will create red lines, while clients will create green lines.</color>",
        "",
        "<color=#e5625e>Q: Can I safely set the duration of lines to an absurd level?</color>",
        "<color=#39cc74>A: Setting the duration to a lower value than originally input, so if you set it to 10s, then 1s, all existing lines with a duration longer than 10s will be lowered to 1 second.</color>",
        "",
        "<color=#e5625e>Q: Why do most things not draw lines?</color>",
        "<color=#39cc74>A: This supposed to be a debugging system, for developers. An in-game alternative to Gizmos. So lines may be added if needed.</color>",
        "",
        "<color=#e5625e>Q: Why is the toggle different for servers and clients?</color>",
        "<color=#39cc74>A: Using the toggle command will, by default, enable lines based on where it was input. Enabling lines on the server will enable server-based lines. Some scripts are client-sided, therefor any lines generated by them, may only generate if the client has debug lines enabled. Same goes for the server.</color>",
    ];
    (true, lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn room_names_parse_like_the_enum() {
        assert_eq!(parse_room_name("hczwarhead"), Some(16));
        assert_eq!(parse_room_name("LCZ914"), Some(10));
        assert_eq!(parse_room_name("42"), Some(42));
        assert_eq!(parse_room_name("nope"), None);
    }

    #[test]
    fn modes() {
        let args = |s: &str| Some(vec![s.to_owned()]);
        assert_eq!(command_mode(None), Ok(Mode::Toggle));
        assert_eq!(command_mode(args("ON").as_deref()), Ok(Mode::Enable));
        assert_eq!(command_mode(args("0").as_deref()), Ok(Mode::Disable));
        assert_eq!(
            command_mode(args("maybe").as_deref()),
            Err("maybe".to_owned())
        );
    }

    #[test]
    fn role_spawn_flags_match_byte_parsing() {
        let flags = |args: &[&str]| {
            let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
            role_spawn_flags(Some(&owned))
        };
        assert_eq!(role_spawn_flags(None), crate::roles::spawn_flags::ALL);
        assert_eq!(flags(&["ClassD"]), crate::roles::spawn_flags::ALL);
        assert_eq!(flags(&["ClassD", "0"]), 0);
        assert_eq!(flags(&["ClassD", "1"]), 1);
        assert_eq!(flags(&["ClassD", "2"]), 2);
        assert_eq!(flags(&["ClassD", "3"]), 3);
        // 15.0 `ShowIntroScreen` (bit 2) passes through unchanged.
        assert_eq!(flags(&["ClassD", "4"]), 4);
        assert_eq!(flags(&["ClassD", "7"]), 7);
        assert_eq!(flags(&["ClassD", "255"]), 255);
        assert_eq!(flags(&["ClassD", " 2 "]), 2);
        // `byte.TryParse` rejects negative and overflowing values: both fall back to `All`.
        assert_eq!(flags(&["ClassD", "-1"]), crate::roles::spawn_flags::ALL);
        assert_eq!(flags(&["ClassD", "256"]), crate::roles::spawn_flags::ALL);
        assert_eq!(flags(&["ClassD", "x"]), crate::roles::spawn_flags::ALL);
    }

    #[test]
    fn ra_role_management_toggles_round_trip_through_the_flags_byte() {
        // `RoleManagementMenu.BuildCommand`: ResetInventory | UseSpawnpoint, both default on.
        for (reset, spawn) in [(true, true), (true, false), (false, true), (false, false)] {
            let flags = u8::from(reset) * crate::roles::spawn_flags::ASSIGN_INVENTORY
                + u8::from(spawn) * crate::roles::spawn_flags::USE_SPAWNPOINT;
            let args = vec!["ClassD".to_owned(), flags.to_string()];
            assert_eq!(role_spawn_flags(Some(&args)), flags, "byte {flags}");
        }
    }

    #[test]
    fn force_role_permission_rules() {
        assert_eq!(
            force_role_permissions(role::CLASS_D, false),
            &[perm::FORCECLASS_WITHOUT_RESTRICTIONS]
        );
        assert!(force_role_permissions(role::CLASS_D, true).contains(&perm::FORCECLASS_SELF));
        assert!(
            force_role_permissions(role::SPECTATOR, false).contains(&perm::FORCECLASS_TO_SPECTATOR)
        );
        assert!(force_role_permissions(role::SPECTATOR, true).contains(&perm::OVERWATCH));
        // The Filmmaker takes the default branch: no `ForceclassToSpectator` for others.
        assert_eq!(
            force_role_permissions(role::FILMMAKER, false),
            &[perm::FORCECLASS_WITHOUT_RESTRICTIONS]
        );
        assert!(
            force_role_permissions(role::FILMMAKER, true).contains(&perm::FORCECLASS_SELF),
            "the Filmmaker is a non-playable role but not a spectator"
        );
    }
}
