//! Round and facility commands: locks (`RoundLockCommand`, `LobbyLockCommand`),
//! `RoundTimeCommand`, the warhead (`WarheadCommand`, `ServerEventCommand`),
//! `DecontaminationCommand`, broadcasts, CASSIE (`CassieCommand` and friends, queued through
//! `cassie::Queue`), doors (`BaseDoorCommand` and its children incl. `DestroyDoorCommand` and
//! `RepairDoorCommand`, `DoorsListCommand`, `DoorTPCommand`), the elevators (`ElevatorCommand`
//! and its children) and waves (`WaveCommand` list, forcepause and spawn).
//!
//! Not ported yet: `LockdownCommand`, `CleanupCommand`, and the other `wave` subcommands
//! (`set`, `debug`).

use sl_admin::logs::{LogType, Module};
use sl_admin::permissions::perm;
use sl_net::server::RELIABLE;

use super::{Entry, affected};
use crate::admin::command::{CommandDef, Outcome, Registry};
use crate::admin::text::{
    format_arguments, format_float_fixed, parse_bool, parse_float, parse_float_any,
};
use crate::admin::{Ctx, Sender, broadcast, targets};
use crate::decontamination::Status;
use crate::doors::{DoorInfo, lock};
use crate::intercom::State;
use crate::respawn::Wave;
use crate::zones::zone;

pub fn commands() -> Vec<Entry> {
    vec![
        Entry::new(
            "RoundLockCommand",
            CommandDef::new(
                "roundlock",
                "Locks or unlocks the current round (prevents it from ending).",
                round_lock,
            )
            .aliases(&["rl", "rlock"]),
        ),
        Entry::new(
            "LobbyLockCommand",
            CommandDef::new(
                "lobbylock",
                "Locks or unlocks the lobby (prevents the round from starting).",
                lobby_lock,
            )
            .aliases(&["ll", "llock"]),
        ),
        Entry::new(
            "RoundTimeCommand",
            CommandDef::new(
                "roundtime",
                "Displays the current round duration.",
                round_time,
            )
            .aliases(&["rtime", "rt"]),
        ),
        Entry::new(
            "WarheadCommand",
            CommandDef::new("warhead", "Manages the alpha warhead.", warhead)
                .aliases(&["wh"])
                .usage(&["SubCommand"])
                .subcommands(warhead_subcommands),
        ),
        Entry::new(
            "CleanupCommand",
            CommandDef::new(
                "cleanup",
                "Controls and cleans several elements of the map.",
                cleanup,
            )
            .usage(&["ragdolls/items/decals/blood/bulletholes"])
            .subcommands(cleanup_subcommands),
        ),
        Entry::new(
            "DmsCommand",
            CommandDef::new(
                "deadmanswitch",
                "Manages the Deadman's Switch.",
                deadman_switch,
            )
            .aliases(&["dms"])
            .usage(&["force/toggle/get/set"])
            .subcommands(dms_subcommands),
        ),
        Entry::new(
            "ServerEventCommand",
            CommandDef::new(
                "SERVER_EVENT",
                "Various server event controls",
                server_event,
            )
            .usage(&["SubCommand"])
            .subcommands(server_event_subcommands),
        ),
        Entry::new(
            "DecontaminationCommand",
            CommandDef::new(
                "decontamination",
                "Controls the LCZ decontamination.",
                decontamination,
            )
            .aliases(&["decont"])
            .usage(&["status/enable/disable/settime"])
            .subcommands(decontamination_subcommands),
        ),
        Entry::new(
            "OverchargeCommand",
            CommandDef::new(
                "overcharge",
                "Turns lights off in heavy and optionally heavy and light.",
                overcharge,
            )
            .aliases(&["ocharge", "flicker", "blackout"])
            .usage(&["Zone ID", "Duration"]),
        ),
        Entry::new(
            "IntercomResetCommand",
            CommandDef::new(
                "intercom-reset",
                "Resets the timer on the intercom to ready-to-speak.",
                intercom_reset,
            )
            .aliases(&["icomreset", "ir"]),
        ),
        Entry::new(
            "IntercomTimeoutCommand",
            CommandDef::new(
                "intercom-timeout",
                "Times out the intercom system if it's currently in use.",
                intercom_timeout,
            )
            .aliases(&["icomstop", "icomtimeout", "it"]),
        ),
        Entry::new(
            "IntercomSpeakCommand",
            CommandDef::new(
                "icom",
                "Toggles global voice over the intercom.",
                intercom_speak,
            )
            .aliases(&["speak"])
            .usage(&["%player%", "enable/disable"]),
        ),
        Entry::new(
            "IntercomTextCommand",
            CommandDef::new("intercomtext", "Changes the intercom text.", intercom_text)
                .aliases(&["icomtxt"])
                .usage(&["text"]),
        ),
        Entry::new(
            "ChangeColorCommand",
            CommandDef::new(
                "changecolor",
                "Changes the color of the lights in the room you are currently in.",
                change_color,
            )
            .aliases(&["changec", "ccolor"])
            .usage(&["r", "g", "b"]),
        ),
        Entry::new(
            "CassieClear",
            CommandDef::new("clearcassie", "Clears cassie message queue.", cassie_clear)
                .aliases(&["cassieclear"]),
        ),
        Entry::new(
            "CassieCommand",
            CommandDef::new(
                "cassie",
                "Sends an announcement over the CASSIE system.",
                cassie,
            )
            .usage(&["message"]),
        ),
        Entry::new(
            "CassieSilentCommand",
            CommandDef::new(
                "cassie_silent",
                "Sends a silent (no preceding tone) announcement over the CASSIE system.",
                cassie_silent,
            )
            .aliases(&["cassie_silentnoise", "cassie_sn", "cassie_sl"])
            .usage(&["message"]),
        ),
        Entry::new(
            "CassieAdvancedCommand",
            CommandDef::new(
                "cassieadvanced",
                "Sends an announcement over the CASSIE system with custom subtitle.",
                cassie_advanced,
            )
            .usage(&["message"]),
        ),
        Entry::new(
            "CassieWordsCommand",
            CommandDef::new("cassiewords", "Lists CASSIE words.", cassie_words),
        ),
        Entry::new(
            "BroadcastCommand",
            CommandDef::new(
                "broadcast",
                "Sends an administrative broadcast to all players.",
                broadcast_all,
            )
            .aliases(&["bc", "alert"])
            .usage(&["Duration", "BroadcastFlag (Optional)", "Message"]),
        ),
        Entry::new(
            "PlayerBroadcastCommand",
            CommandDef::new(
                "playerbroadcast",
                "Sends an administrative broadcast to specific player(s).",
                broadcast_players,
            )
            .aliases(&["pbc"])
            .usage(&[
                "%player%",
                "Duration",
                "BroadcastFlag (Optional)",
                "Message",
            ]),
        ),
        Entry::new(
            "ClearBroadcastCommand",
            CommandDef::new(
                "clearbroadcasts",
                "Clears all active administrative broadcasts.",
                clear_broadcasts,
            )
            .aliases(&["cl", "clearbc", "bcclear", "clearalert", "alertclear"]),
        ),
        Entry::new(
            "OpenDoorCommand",
            CommandDef::new("open", "Opens a specified door.", open_door)
                .aliases(&["opendoor", "o"])
                .usage(&["%door%"]),
        ),
        Entry::new(
            "CloseDoorCommand",
            CommandDef::new("close", "Closes a specified door.", close_door)
                .aliases(&["closedoor", "c"])
                .usage(&["%door%"]),
        ),
        Entry::new(
            "LockDoorCommand",
            CommandDef::new("lock", "Locks a specified door.", lock_door)
                .aliases(&["lockdoor", "l"])
                .usage(&["%door%"]),
        ),
        Entry::new(
            "UnlockDoorCommand",
            CommandDef::new("unlock", "Unlocks a specified door.", unlock_door)
                .aliases(&["unlockdoor", "ul"])
                .usage(&["%door%"]),
        ),
        Entry::new(
            "DoorsListCommand",
            CommandDef::new("doorslist", "Lists all valid door names.", doors_list)
                .aliases(&["doors", "dl"]),
        ),
        Entry::new(
            "DestroyDoorCommand",
            CommandDef::new("destroy", "Destroys a specified door.", destroy_door)
                .aliases(&["destroydoor"])
                .usage(&["%door%"]),
        ),
        Entry::new(
            "RepairDoorCommand",
            CommandDef::new("repair", "Repairs a specified door.", repair_door)
                .aliases(&["repairdoor"])
                .usage(&["%door%"]),
        ),
        Entry::new(
            "LockdownCommand",
            CommandDef::new("lockdown", "Locks all the doors in the facility.", lockdown)
                .aliases(&["ld"])
                .usage(&["ZoneID Filter", "Duration (Optional)"]),
        ),
        Entry::new(
            "DoorTPCommand",
            CommandDef::new(
                "doortp",
                "Teleports player(s) to the specified door.",
                door_tp,
            )
            .aliases(&["dtp", "doorteleport"])
            .usage(&["%player%", "%door%"]),
        ),
        Entry::new(
            "ElevatorCommand",
            CommandDef::new(
                "elevator",
                "Allows to check status of all elevators and force an elevator to move to a specific floor.",
                elevator,
            )
            .aliases(&["lift", "elev", "el", "lt"])
            .usage(&["list/lock/send/teleport/unlock", "Elevator ID / \"all\""])
            .subcommands(elevator_subcommands),
        ),
        Entry::new(
            "WaveCommand",
            CommandDef::new(
                "wave",
                "Controls or displays information about the Wave system.",
                wave,
            )
            .aliases(&["wv"])
            .usage(&["set/get/list/spawn", "<wave>", "[type] [value]"])
            .subcommands(wave_subcommands),
        ),
    ]
}

/// `ChangeColorCommand`: the current room's light controller.
fn change_color(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    let Sender::Player(conn) = sender else {
        return (false, "You must be in-game to use this command!".to_owned());
    };
    if !ctx.session.role(*conn).is_some_and(|r| r.is_alive()) {
        return (
            false,
            "You need to be alive to run this command!".to_owned(),
        );
    }
    let Some(room) = ctx.session.current_room(*conn) else {
        return (false, "You are not in a a room!".to_owned());
    };
    if !ctx.session.room_has_light(room) {
        return (
            false,
            "You are not in a room that supports changing lights color!".to_owned(),
        );
    }
    if args.is_empty() {
        ctx.session
            .set_room_color(Some(room), [0.0, 0.0, 0.0, 0.0], ctx.world);
        return (
            true,
            "Done! Reset warhead lights to default color.".to_owned(),
        );
    }
    if args.len() < 3 {
        return (false, "Type 3 numbers, eg: 255 255 255".to_owned());
    }
    let mut values = [0.0f32; 3];
    for (value, arg) in values.iter_mut().zip(&args[..3]) {
        let Ok(parsed) = arg.parse::<f32>() else {
            return (
                false,
                "Invalid input. Type 3 numbers, eg: 255 255 255".to_owned(),
            );
        };
        *value = parsed;
    }
    ctx.session.set_room_color(
        Some(room),
        [values[0] / 255.0, values[1] / 255.0, values[2] / 255.0, 1.0],
        ctx.world,
    );
    let text = format!(
        "{} changed color of lights in a room to {} {} {} .",
        ctx.log_name(sender),
        crate::admin::text::format_float(values[0]),
        crate::admin::text::format_float(values[1]),
        crate::admin::text::format_float(values[2])
    );
    game_changing(ctx, &text);
    (true, "Done!".to_owned())
}

/// Sends a CASSIE payload to every ready client (`SendToAuthenticated`).
fn send_cassie(ctx: &mut Ctx, packet: &[u8]) {
    for &conn in ctx.join_order {
        if ctx.server.is_ready(conn) {
            ctx.server.send_packed(conn, packet, RELIABLE, ctx.now);
        }
    }
}

/// `CassieCommand`.
fn cassie(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ANNOUNCER) {
        return (false, e);
    }
    if args.is_empty() {
        return (
            false,
            "To execute this command provide at least 1 argument!
Usage: cassie [message] "
                .to_owned(),
        );
    }
    let text = format_arguments(args, 0).to_uppercase();
    let log = format!(
        "{} started a cassie announcement: {}.",
        ctx.log_name(sender),
        text
    );
    game_changing(ctx, &log);
    // new CassieAnnouncement(new CassieTtsPayload(text), 0f, 0f).AddToQueue().
    ctx.session.cassie_enqueue(crate::cassie::Announcement::new(
        crate::announcements::Payload::tts(text, true, true),
        0.0,
        0.0,
    ));
    (true, "Announcement sent!".to_owned())
}

/// `CassieSilentCommand`.
fn cassie_silent(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ANNOUNCER) {
        return (false, e);
    }
    if args.is_empty() {
        return (
            false,
            "To execute this command provide at least 1 argument!
Usage: cassie_silent [message] "
                .to_owned(),
        );
    }
    let text = format_arguments(args, 0).to_uppercase();
    let log = format!(
        "{} started a silent cassie announcement: {}.",
        ctx.log_name(sender),
        text
    );
    game_changing(ctx, &log);
    ctx.session.cassie_enqueue(crate::cassie::Announcement::new(
        crate::announcements::Payload::tts(text, true, false),
        0.0,
        0.0,
    ));
    (true, "Silent announcement sent!".to_owned())
}

/// `CassieTtsPayload.SubtitleMode` names, as `Enum.ToString` prints them.
const SUBTITLE_MODES: [&str; 4] = ["None", "Automatic", "Custom", "FromTranslation"];

fn parse_subtitle_mode(text: &str) -> Option<usize> {
    if let Ok(value) = text.parse::<usize>() {
        return (value < SUBTITLE_MODES.len()).then_some(value);
    }
    SUBTITLE_MODES
        .iter()
        .position(|name| name.eq_ignore_ascii_case(text))
}

/// `CassieAdvancedCommand`.
fn cassie_advanced(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ANNOUNCER) {
        return (false, e);
    }
    let allowed = [0, 1, 2];
    let mode = args.first().and_then(|a| parse_subtitle_mode(a));
    let Some(mode) = mode.filter(|m| allowed.contains(m)) else {
        return (
            false,
            "First argument should specify one of the following subtitle modes: None, Automatic, Custom"
                .to_owned(),
        );
    };
    let background = match args.get(1) {
        Some(v) if v.eq_ignore_ascii_case("true") => true,
        Some(v) if v.eq_ignore_ascii_case("false") => false,
        _ => {
            return (
                false,
                "Second argument should be a bool specifying if background noises should play."
                    .to_owned(),
            );
        }
    };
    if args.len() < 3 {
        return (false, "Announcement is empty".to_owned());
    }
    let payload = if mode == 2 {
        let Ok(words) = args[2].parse::<usize>() else {
            return (
                false,
                "For custom subtitles, the third argument should represent the number of words to be used as the custom subtitle content."
                    .to_owned(),
            );
        };
        if args.len() < 4 {
            return (false, "Announcement is empty".to_owned());
        }
        let split = (3 + words).min(args.len());
        let subtitles = format_arguments(&args[3..split], 0);
        let content = format_arguments(args, split).to_uppercase();
        crate::announcements::Payload::custom(content, subtitles, background)
    } else {
        let content = format_arguments(args, 2).to_uppercase();
        crate::announcements::Payload::tts(content, mode == 1, background)
    };
    let log = format!(
        "{} started an advanced cassie announcement: {}.",
        ctx.log_name(sender),
        format_arguments(args, 0)
    );
    game_changing(ctx, &log);
    ctx.session
        .cassie_enqueue(crate::cassie::Announcement::new(payload, 0.0, 0.0));
    (true, "Announcement sent!".to_owned())
}

/// `CassieClear`.
fn cassie_clear(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ANNOUNCER) {
        return (false, e);
    }
    let text = format!("{} ran the clearcassie command", ctx.log_name(sender));
    game_changing(ctx, &text);
    let packet = ctx.session.cassie_clear();
    send_cassie(ctx, &packet);
    (true, "Cleared Cassie word queue!".to_owned())
}

/// `CassieWordsCommand`: the API names, optionally filtered by a case-insensitive regex.
fn cassie_words(args: &[&str], _sender: &Sender, ctx: &mut Ctx) -> Outcome {
    let Some(db) = ctx.session.cassie_database() else {
        return (false, "Unable to fetch line database.".to_owned());
    };
    let names: Vec<&str> = match args.first() {
        Some(pattern) => match regex::RegexBuilder::new(pattern)
            .case_insensitive(true)
            .build()
        {
            Ok(re) => db.api_names().filter(|n| re.is_match(n)).collect(),
            // The Regex constructor throws; CommandProcessor catches it and replies with
            // the exception text.
            Err(e) => {
                return (false, format!("Command execution failed! Error: {e}"));
            }
        },
        None => db.api_names().collect(),
    };
    (true, format!("CASSIE words: {}", names.join(" ")))
}

/// `FacilityZone` names, as `Enum.ToString` prints them.
fn zone_name(zone: i32) -> String {
    match zone {
        zone::NONE => "None",
        zone::LIGHT_CONTAINMENT => "LightContainment",
        zone::HEAVY_CONTAINMENT => "HeavyContainment",
        zone::ENTRANCE => "Entrance",
        zone::SURFACE => "Surface",
        zone::OTHER => "Other",
        other => return other.to_string(),
    }
    .to_owned()
}

/// `Enum.TryParse<FacilityZone>`: a name (ignoring case) or a number, `None` included.
fn parse_zone(text: &str) -> Option<i32> {
    if let Ok(value) = text.parse::<i32>() {
        return Some(value);
    }
    [
        zone::NONE,
        zone::LIGHT_CONTAINMENT,
        zone::HEAVY_CONTAINMENT,
        zone::ENTRANCE,
        zone::SURFACE,
        zone::OTHER,
    ]
    .into_iter()
    .find(|z| zone_name(*z).eq_ignore_ascii_case(text))
}

/// `OverchargeCommand`: flickers the lights of a zone, or of the whole facility.
fn overcharge(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ROUND_EVENTS) {
        return (false, e);
    }
    if args.is_empty() {
        return (
            false,
            "To use this, type at least 1 argument(s)! (some parameters are missing)
Usage: overcharge [Zone ID] [Duration] "
                .to_owned(),
        );
    }
    let has_zone = args.len() >= 2;
    let Some(duration) = parse_float(args[usize::from(has_zone)]) else {
        return (false, "Specified duration is invalid.".to_owned());
    };
    let zone = if has_zone {
        match parse_zone(args[0]) {
            Some(zone) => zone,
            None => return (false, "Specified zone is invalid.".to_owned()),
        }
    } else {
        zone::NONE
    };
    let where_ = if zone == zone::NONE {
        "the facility".to_owned()
    } else {
        zone_name(zone)
    };
    let log = format!(
        "{} has turned off lights in {} for {} seconds.",
        ctx.log_name(sender),
        where_,
        duration
    );
    game_changing(ctx, &log);
    ctx.session
        .overcharge(ctx.world, (zone != zone::NONE).then_some(zone), duration);
    let response = if zone == zone::NONE {
        format!("Turned off lights in the facility for {duration} seconds.")
    } else {
        format!("Turned off lights in {where_} for {duration} seconds.")
    };
    (true, response)
}

/// `IntercomState` names, as `Enum.ToString` prints them.
fn intercom_state_name(state: State) -> &'static str {
    match state {
        State::Ready => "Ready",
        State::Starting => "Starting",
        State::InUse => "InUse",
        State::Cooldown => "Cooldown",
        State::NotFound => "NotFound",
    }
}

/// `IntercomResetCommand`.
fn intercom_reset(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_any_permission(
        sender,
        &[
            perm::ROUND_EVENTS,
            perm::FACILITY_MANAGEMENT,
            perm::PLAYERS_MANAGEMENT,
        ],
    ) {
        return (false, e);
    }
    let state = ctx.session.intercom_state();
    if state != State::Cooldown {
        return (
            false,
            format!(
                "Intercom is not currently on cooldown. Current state: {}",
                intercom_state_name(state)
            ),
        );
    }
    ctx.session
        .intercom_set_state(State::Ready, ctx.world, ctx.server, ctx.now);
    let text = format!("{} reset the intercom cooldown.", ctx.log_name(sender));
    ctx.server_log(
        Module::Administrative,
        &text,
        LogType::RemoteAdminActivityMisc,
    );
    (true, "Done! Intercom cooldown reset.".to_owned())
}

/// `IntercomSpeakCommand`: without a target the sender toggles their own override.
fn intercom_speak(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::BROADCASTING) {
        return (false, e);
    }
    if args.is_empty() {
        let Sender::Player(conn) = sender else {
            return (false, "You must be in-game to use this command!".to_owned());
        };
        let enabled = !ctx.session.intercom_override(*conn);
        if !ctx.session.set_intercom_override(*conn, enabled) {
            return (
                false,
                "Failed to set override flags. User or intercom is null.".to_owned(),
            );
        }
        let text = format!(
            "{} toggled global intercom transmission.",
            ctx.log_name(sender)
        );
        ctx.server_log(
            Module::Administrative,
            &text,
            LogType::RemoteAdminActivityMisc,
        );
        return (
            true,
            format!(
                "Done! Global voice over the intercom toggled {}.",
                if enabled { "on" } else { "off" }
            ),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    let Some(rest) = t.rest.as_ref().filter(|rest| !rest.is_empty()) else {
        return (false, "Invalid argument, state was not defined.".to_owned());
    };
    let state = parse_intercom_state(&rest[0]);
    let mut enabled = false;
    let mut names = Vec::new();
    for target in t.players {
        // An unrecognized word toggles each target, like the command's switch default.
        let value = state.unwrap_or(!ctx.session.intercom_override(target));
        enabled = value;
        if ctx.session.set_intercom_override(target, value) {
            names.push(ctx.logged_name(target));
        }
    }
    if !names.is_empty() {
        let text = format!(
            "{} {} global intercom transmission for player{}{}.",
            ctx.log_name(sender),
            if enabled { "enabled" } else { "disabled" },
            if names.len() == 1 { " " } else { "s " },
            names.join(", ")
        );
        ctx.server_log(
            Module::Administrative,
            &text,
            LogType::RemoteAdminActivityMisc,
        );
    }
    (true, affected(names.len()))
}

/// `IntercomTextCommand`: without arguments the override text is cleared.
fn intercom_text(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::BROADCASTING) {
        return (false, e);
    }
    if args.is_empty() {
        if !ctx.session.set_intercom_text(None, ctx.world) {
            return (
                false,
                "Intercom text reset failed. Display not found.".to_owned(),
            );
        }
        let text = format!("{} cleared the intercom text.", ctx.log_name(sender));
        game_changing(ctx, &text);
        return (true, "Reset intercom text.".to_owned());
    }
    let text = args.join(" ");
    let text = text.trim();
    if !ctx.session.set_intercom_text(Some(text), ctx.world) {
        return (
            false,
            "Intercom text override failed. Display not found.".to_owned(),
        );
    }
    let log = format!(
        "{} set the intercom text to \"{text}\".",
        ctx.log_name(sender)
    );
    game_changing(ctx, &log);
    (true, format!("Set intercom text to: {text}"))
}

/// `IntercomSpeakCommand`'s state word; `None` toggles each target.
fn parse_intercom_state(text: &str) -> Option<bool> {
    match text.to_uppercase().as_str() {
        "ENABLED" | "ENABLE" | "TRUE" | "1" => Some(true),
        "DISABLED" | "DISABLE" | "FALSE" | "0" => Some(false),
        _ => None,
    }
}

/// `IntercomTimeoutCommand`.
fn intercom_timeout(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_any_permission(
        sender,
        &[
            perm::KICKING_AND_SHORT_TERM_BANNING,
            perm::BANNING_UP_TO_DAY,
            perm::LONG_TERM_BANNING,
            perm::ROUND_EVENTS,
            perm::FACILITY_MANAGEMENT,
            perm::PLAYERS_MANAGEMENT,
        ],
    ) {
        return (false, e);
    }
    ctx.session
        .intercom_set_state(State::Cooldown, ctx.world, ctx.server, ctx.now);
    let text = format!("{} timed out the intercom speaker.", ctx.log_name(sender));
    ctx.server_log(
        Module::Administrative,
        &text,
        LogType::RemoteAdminActivityMisc,
    );
    (true, "Done! Intercom speaker timed out.".to_owned())
}

fn game_changing(ctx: &mut Ctx, text: &str) {
    ctx.server_log(
        Module::Administrative,
        text,
        LogType::RemoteAdminActivityGameChanging,
    );
}

/// `RoundLockCommand`: toggles, or sets with an enable/disable argument.
fn round_lock(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ROUND_EVENTS) {
        return (false, e);
    }
    let mut locked = !ctx.session.round_locked();
    if let Some(a) = args.first() {
        match a.to_lowercase().as_str() {
            "1" | "true" | "enable" | "on" => locked = true,
            "0" | "false" | "disable" | "off" => locked = false,
            _ => {}
        }
    }
    ctx.session.set_round_locked(locked);
    if locked {
        ctx.session
            .cancel_round_ending(ctx.world, ctx.server, ctx.now);
    }
    let state = if locked { "enabled" } else { "disabled" };
    let text = format!("{} {state} round lock.", ctx.log_name(sender));
    game_changing(ctx, &text);
    (true, format!("Round lock {state}!"))
}

/// `LobbyLockCommand`.
fn lobby_lock(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ROUND_EVENTS) {
        return (false, e);
    }
    if ctx.session.round.started() {
        return (
            false,
            "This command can only be ran while in the lobby.".to_owned(),
        );
    }
    ctx.session.round.lobby_lock = !ctx.session.round.lobby_lock;
    let state = if ctx.session.round.lobby_lock {
        "enabled"
    } else {
        "disabled"
    };
    let text = format!("{} {state} lobby lock.", ctx.log_name(sender));
    game_changing(ctx, &text);
    (true, format!("Lobby lock {state}!"))
}

/// `TimeSpan.ToString("hh\:mm\:ss\.fff")`.
pub(crate) fn format_round_time(seconds: f64) -> String {
    format_round_time_millis((seconds * 1000.0).floor() as u64)
}

fn format_round_time_millis(ms: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        (ms / 3_600_000) % 24,
        (ms / 60_000) % 60,
        (ms / 1000) % 60,
        ms % 1000
    )
}

/// `RoundTimeCommand`.
fn round_time(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    round_time_response(ctx.session.round_length(ctx.now))
}

fn round_time_response(elapsed_seconds: Option<f64>) -> Outcome {
    // PB1's RoundLength uses Mono TimeSpan.FromSeconds. For nonnegative
    // elapsed times it adds half a millisecond before truncating to ticks.
    let ms = elapsed_seconds
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map_or(0, |seconds| (seconds * 1000.0 + 0.5) as u64);
    if ms == 0 {
        return (false, "The round has not started yet!".to_owned());
    }
    (
        true,
        format!("Round time: {}", format_round_time_millis(ms)),
    )
}

fn warhead_subcommands() -> Registry {
    Registry::of([
        CommandDef::new(
            "cancel",
            "Stops the alpha warhead detonation sequence.",
            warhead_cancel,
        )
        .aliases(&["stop", "c"]),
        CommandDef::new(
            "detonate",
            "Starts the alpha warhead detonation sequence.",
            warhead_detonate,
        )
        .aliases(&["det", "start"]),
        CommandDef::new("disable", "Disables the alpha warhead.", warhead_disable).aliases(&["d"]),
        CommandDef::new("enable", "Enables the alpha warhead.", warhead_enable).aliases(&["e"]),
        CommandDef::new(
            "instant",
            "Instantly detonates the alpha warhead.",
            warhead_instant,
        )
        .aliases(&["insdet", "inst", "i"]),
        CommandDef::new(
            "lock",
            "Locks the alpha warhead detonation so it cannot be activated.",
            warhead_lock,
        )
        .aliases(&["l", "lck"]),
        CommandDef::new(
            "settime",
            "Sets the remaining time to detonation.",
            warhead_set_time,
        )
        .aliases(&["time", "st"])
        .usage(&["time (seconds)"]),
        CommandDef::new(
            "status",
            "Returns the status of the alpha warhead.",
            warhead_status,
        )
        .aliases(&["s"]),
    ])
}

/// `WarheadCommand`.
fn warhead(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    warhead_subcommands().execute_parent(args, sender, ctx, |_, _, _| {
        (false, "Please specify a valid subcommand!".to_owned())
    })
}

/// `CleanupCommand`.
fn cleanup(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    cleanup_subcommands().execute_parent(args, sender, ctx, |_, _, _| {
        (
            false,
            "Please specify a valid subcommand (ragdolls/items/decals/blood/bulletholes)."
                .to_owned(),
        )
    })
}

fn cleanup_subcommands() -> Registry {
    Registry::of([
        CommandDef::new("blood", "Cleans up blood from the map.", cleanup_blood).aliases(&["bl"]),
        CommandDef::new(
            "bulletholes",
            "Cleans up bulled holes from the map.",
            cleanup_bullet_holes,
        )
        .aliases(&["bh", "bullets"]),
        CommandDef::new(
            "corpses",
            "Cleans up ragdolls from the map.",
            cleanup_corpses,
        )
        .aliases(&["corpse", "ragdolls", "ragdoll", "r", "c", "0"]),
        CommandDef::new("items", "Cleans up items from the map.", cleanup_items)
            .aliases(&["item", "i", "1"]),
    ])
}

/// `Cleanup.BloodCommand`.
fn cleanup_blood(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    let amount = args
        .first()
        .and_then(|a| a.parse::<i32>().ok())
        .unwrap_or(i32::MAX);
    let packet = crate::decals::cleanup_packet(crate::decals::pool::BLOOD, amount);
    ctx.session
        .send_to_authenticated(ctx.server, &packet, ctx.now);
    let text = format!("{} has force-cleaned up blood.", ctx.log_name(sender));
    game_changing(ctx, &text);
    (true, "Cleaned up blood!".to_owned())
}

/// `Cleanup.BulletHolesCommand`: every pool but `None` and `Blood`.
fn cleanup_bullet_holes(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    let amount = args
        .first()
        .and_then(|a| a.parse::<i32>().ok())
        .unwrap_or(i32::MAX);
    for pool in [
        crate::decals::pool::BULLET,
        crate::decals::pool::BUCKSHOT,
        crate::decals::pool::GLASS_CRACK,
    ] {
        let packet = crate::decals::cleanup_packet(pool, amount);
        ctx.session
            .send_to_authenticated(ctx.server, &packet, ctx.now);
    }
    let text = format!(
        "{} has force-cleaned up bullet holes.",
        ctx.log_name(sender)
    );
    game_changing(ctx, &text);
    (true, "Cleaned up bullet holes!".to_owned())
}

/// `Cleanup.CorpsesCommand`: the newest ragdolls go first.
fn cleanup_corpses(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    let requested = args.first().and_then(|a| a.parse::<i32>().ok());
    let destroyed = match requested {
        Some(n) if n < 0 => n,
        Some(n) => ctx
            .session
            .cleanup_ragdolls(n as usize, ctx.world, ctx.server, ctx.now) as i32,
        None => ctx
            .session
            .cleanup_ragdolls(usize::MAX, ctx.world, ctx.server, ctx.now) as i32,
    };
    let text = format!(
        "{} has force-cleaned up {destroyed} ragdolls.",
        ctx.log_name(sender)
    );
    game_changing(ctx, &text);
    (true, format!("{destroyed} ragdolls have been deleted."))
}

/// `Cleanup.ItemsCommand`.
fn cleanup_items(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    let requested = args.first().and_then(|a| a.parse::<i32>().ok());
    let destroyed = match requested {
        Some(n) if n < 0 => n,
        Some(n) => ctx
            .session
            .cleanup_items(n as usize, ctx.world, ctx.server, ctx.now) as i32,
        None => ctx
            .session
            .cleanup_items(usize::MAX, ctx.world, ctx.server, ctx.now) as i32,
    };
    let text = format!(
        "{} has force-cleaned up {destroyed} items.",
        ctx.log_name(sender)
    );
    game_changing(ctx, &text);
    (true, format!("{destroyed} items have been deleted."))
}

/// `DmsCommand` (`deadmanswitch`).
fn deadman_switch(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    dms_subcommands().execute_parent(args, sender, ctx, |_, _, _| {
        (false, "Please specify a valid subcommand!".to_owned())
    })
}

fn dms_subcommands() -> Registry {
    Registry::of([
        CommandDef::new("force", "Forces the Deadman's Switch to begin.", dms_force)
            .aliases(&["f"]),
        CommandDef::new(
            "get",
            "Gets the current value of the Deadman's Switch timer.",
            dms_get,
        )
        .aliases(&["g"]),
        CommandDef::new(
            "set",
            "Sets the current value of the Deadman's Switch timer.",
            dms_set,
        )
        .aliases(&["s"]),
        CommandDef::new(
            "toggle",
            "Toggles whether the Deadman's Switch is enabled and can tick down.",
            dms_toggle,
        )
        .aliases(&["t"]),
    ])
}

/// `Dms.ForceCommand`.
fn dms_force(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::WARHEAD_EVENTS) {
        return (false, e);
    }
    if ctx.session.deadman_sequence_active() {
        return (false, "DMS is already in progress.".to_owned());
    }
    ctx.session
        .initiate_deadman(ctx.players, ctx.world, ctx.server, ctx.now);
    let text = format!("{} forced the DMS sequence.", ctx.log_name(sender));
    game_changing(ctx, &text);
    (true, "DMS sequence has been forced.".to_owned())
}

/// `Dms.GetCommand`.
fn dms_get(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::WARHEAD_EVENTS) {
        return (false, e);
    }
    if ctx.session.deadman_sequence_active() {
        return (false, "DMS is already in progress.".to_owned());
    }
    (
        true,
        format!(
            "{}s till DMS triggers.",
            format_float_fixed(ctx.session.deadman_countdown() as f32, 2)
        ),
    )
}

/// `Dms.SetCommand`.
fn dms_set(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::WARHEAD_EVENTS) {
        return (false, e);
    }
    if ctx.session.deadman_sequence_active() {
        return (false, "DMS is already in progress.".to_owned());
    }
    let Some(seconds) = args.first().and_then(|a| parse_float(a)) else {
        return (false, "You must input a valid number.".to_owned());
    };
    ctx.session.set_deadman_countdown(f64::from(seconds));
    (
        true,
        format!(
            "DMS will now trigger in {}s.",
            format_float_fixed(ctx.session.deadman_countdown() as f32, 2)
        ),
    )
}

/// `Dms.ToggleCommand`.
fn dms_toggle(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::WARHEAD_EVENTS) {
        return (false, e);
    }
    let force = ctx
        .session
        .toggle_deadman_force_countdown(ctx.server, ctx.now);
    let state = if force { "on" } else { "off" };
    let text = format!(
        "{} toggled {state} the DMS sequence countdown.",
        ctx.log_name(sender)
    );
    game_changing(ctx, &text);
    (
        true,
        format!("DMS sequence countdown has been toggled {state}."),
    )
}

/// The `WarheadEvents` check and the log line most warhead commands share.
fn warhead_action(sender: &Sender, ctx: &mut Ctx, log: &str) -> Result<(), Outcome> {
    ctx.check_permission(sender, perm::WARHEAD_EVENTS)
        .map_err(|e| (false, e))?;
    let text = format!("{} {log}", ctx.log_name(sender));
    game_changing(ctx, &text);
    Ok(())
}

fn warhead_cancel(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(o) = warhead_action(sender, ctx, "cancelled warhead detonation.") {
        return o;
    }
    ctx.session.cancel_warhead(ctx.world, ctx.now);
    (true, "Detonation has been canceled.".to_owned())
}

fn warhead_detonate(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(o) = warhead_action(sender, ctx, "started warhead detonation.") {
        return o;
    }
    ctx.session.start_warhead(ctx.world, ctx.now);
    (true, "Detonation sequence started.".to_owned())
}

fn warhead_disable(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(o) = warhead_action(sender, ctx, "disabled the warhead.") {
        return o;
    }
    ctx.session.set_warhead_enabled(ctx.world, false);
    (true, "Warhead has been disabled.".to_owned())
}

fn warhead_enable(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(o) = warhead_action(sender, ctx, "enabled the warhead.") {
        return o;
    }
    ctx.session.set_warhead_enabled(ctx.world, true);
    (true, "Warhead has been enabled.".to_owned())
}

fn warhead_instant(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(o) = warhead_action(sender, ctx, "instantly detonated the warhead.") {
        return o;
    }
    ctx.session.force_warhead_time(ctx.world, ctx.now, 0.0);
    (true, "Instant detonation started.".to_owned())
}

fn warhead_lock(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::WARHEAD_EVENTS) {
        return (false, e);
    }
    let Some(locked) = ctx.session.warhead().map(|w| w.locked) else {
        return (false, "Warhead not found".to_owned());
    };
    let text = format!(
        "{} locked the alpha warhead detonation.",
        ctx.log_name(sender)
    );
    game_changing(ctx, &text);
    ctx.session.set_warhead_locked(!locked);
    let state = if locked { "disabled!" } else { "enabled!" };
    (true, format!("Alpha Warhead Lock {state}"))
}

/// `float.TryParse` for the Remote Admin: finite numbers only.
fn warhead_set_time(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::WARHEAD_EVENTS) {
        return (false, e);
    }
    if args.is_empty() {
        return (
            false,
            "To execute this command provide at least 1 argument!\nUsage: settime [time (seconds)] "
                .to_owned(),
        );
    }
    let Some(time) = parse_float(args[0]) else {
        return (
            false,
            "The specified time must be a valid number.".to_owned(),
        );
    };
    let unit = if (time - 1.0).abs() < 0.0001 {
        " second."
    } else {
        " seconds."
    };
    let shown = crate::admin::text::format_float(time);
    let text = format!(
        "{} set remaining time to warhead detonation to {shown}{unit}",
        ctx.log_name(sender)
    );
    game_changing(ctx, &text);
    ctx.session
        .force_warhead_time(ctx.world, ctx.now, f64::from(time));
    (
        true,
        format!("Time remaining to detonation set to {shown}{unit}"),
    )
}

fn warhead_status(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::WARHEAD_EVENTS) {
        return (false, e);
    }
    let enabled = ctx.session.warhead_enabled();
    let text = match ctx.session.warhead() {
        Some(w) if w.detonated() => "Warhead has been detonated.",
        Some(w) if w.in_progress() => "Detonation is in progress.",
        _ if !enabled => "Warhead is disabled.",
        Some(w) if w.cooling_down(ctx.now) => "Warhead is restarting.",
        _ => "Warhead is ready to detonation.",
    };
    (true, text.to_owned())
}

fn server_event_subcommands() -> Registry {
    Registry::of([
        CommandDef::new(
            "DETONATION_CANCEL",
            "Cancels the alpha warhead detonation sequence.",
            event_detonation_cancel,
        ),
        CommandDef::new(
            "DETONATION_INSTANT",
            "Instantly detonates the alpha warhead.",
            event_detonation_instant,
        ),
        CommandDef::new(
            "DETONATION_START",
            "Force the alpha warhead detonation to start.",
            event_detonation_start,
        ),
        CommandDef::new(
            "ROUND_RESTART",
            "Restarts the current round.",
            event_round_restart,
        )
        .aliases(&["RR", "RESTART", "ROUNDRESTART"]),
        CommandDef::new(
            "TERMINATE_UNCONN",
            "Terminates unconnected players.",
            event_terminate_unconnected,
        ),
    ])
}

/// `ServerEventCommand`.
fn server_event(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    server_event_subcommands().execute_parent(args, sender, ctx, |_, _, _| {
        (false, "Invalid subcommand!".to_owned())
    })
}

/// Runs `f` with the warhead lock lifted, as the server event commands do.
fn unlocked_warhead(ctx: &mut Ctx, f: impl FnOnce(&mut Ctx)) {
    let locked = ctx.session.warhead().is_some_and(|w| w.locked);
    ctx.session.set_warhead_locked(false);
    f(ctx);
    ctx.session.set_warhead_locked(locked);
}

fn event_detonation_cancel(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::WARHEAD_EVENTS) {
        return (false, e);
    }
    unlocked_warhead(ctx, |ctx| {
        ctx.session.cancel_warhead(ctx.world, ctx.now);
    });
    let text = format!("{} cancelled warhead detonation.", ctx.log_name(sender));
    game_changing(ctx, &text);
    (true, "Warhead detonation cancelled.".to_owned())
}

fn event_detonation_instant(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::WARHEAD_EVENTS) {
        return (false, e);
    }
    ctx.session.force_warhead_time(ctx.world, ctx.now, 0.0);
    let text = format!("{} instantly detonated the warhead.", ctx.log_name(sender));
    game_changing(ctx, &text);
    (true, "Warhead will detonate instantly.".to_owned())
}

/// `DetonationStartCommand`: `InstantPrepare` clears the cooldown, then a start with the lock
/// lifted.
fn event_detonation_start(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::WARHEAD_EVENTS) {
        return (false, e);
    }
    unlocked_warhead(ctx, |ctx| {
        ctx.session.start_warhead_prepared(ctx.world, ctx.now);
    });
    let text = format!("{} started warhead detonation.", ctx.log_name(sender));
    game_changing(ctx, &text);
    (true, "Warhead detonation started.".to_owned())
}

fn event_round_restart(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ROUND_EVENTS) {
        return (false, e);
    }
    let text = format!("{} forced round restart.", ctx.log_name(sender));
    game_changing(ctx, &text);
    ctx.requests.restart_round = true;
    (true, "Round restart forced.".to_owned())
}

/// `TerminateUnconnectedCommand`: connections without a player object.
fn event_terminate_unconnected(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ROUND_EVENTS) {
        return (false, e);
    }
    let unconnected: Vec<_> = ctx
        .server
        .connections()
        .filter(|c| ctx.players.get(*c).is_none())
        .collect();
    for conn in unconnected {
        ctx.server.disconnect(conn);
    }
    let text = format!("{} terminated unconnected players.", ctx.log_name(sender));
    game_changing(ctx, &text);
    (true, "Terminated unconnected players.".to_owned())
}

fn decontamination_subcommands() -> Registry {
    Registry::of([
        CommandDef::new(
            "settime",
            "Sets the LCZ decontamination elapsed time of the ACTUAL (not timer) seconds.",
            decont_set_time,
        ),
        CommandDef::new(
            "disable",
            "Disables the LCZ decontamination.",
            decont_disable,
        )
        .aliases(&["d", "0", "off"]),
        CommandDef::new("enable", "Enables the LCZ decontamination.", decont_enable)
            .aliases(&["e", "1", "on"]),
        CommandDef::new(
            "force",
            "Forces the LCZ decontamination to begin.",
            decont_force,
        )
        .aliases(&["f"]),
        CommandDef::new(
            "status",
            "Returns status of the LCZ decontamination.",
            decont_status,
        )
        .aliases(&["s", "c", "check"]),
    ])
}

/// `DecontaminationCommand`.
fn decontamination(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    decontamination_subcommands().execute_parent(args, sender, ctx, |_, _, _| {
        (
            false,
            "Please specify a valid subcommand (status/enable/disable/settime)!".to_owned(),
        )
    })
}

/// `DecontaminationController.DecontaminationOverride`; `None` without a controller.
fn decont_override(ctx: &Ctx) -> Option<Status> {
    ctx.session.decontamination().map(|d| d.status())
}

fn decont_set(
    sender: &Sender,
    ctx: &mut Ctx,
    status: Status,
    unchanged: (Status, &str),
    log: &str,
    response: &str,
) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ROUND_EVENTS) {
        return (false, e);
    }
    let Some(current) = decont_override(ctx) else {
        return (false, "LCZ decontamination is not available.".to_owned());
    };
    if current == unchanged.0 {
        return (true, unchanged.1.to_owned());
    }
    let text = format!("{} {log}", ctx.log_name(sender));
    game_changing(ctx, &text);
    ctx.session
        .set_decontamination_status(status, ctx.world, ctx.doors);
    (true, response.to_owned())
}

fn decont_disable(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    decont_set(
        sender,
        ctx,
        Status::Disabled,
        (Status::Disabled, "Decontamination is already disabled."),
        "disabled the LCZ decontamination.",
        "Decontamination has been disabled.",
    )
}

fn decont_enable(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    decont_set(
        sender,
        ctx,
        Status::None,
        (Status::None, "Decontamination is already enabled."),
        "enabled the LCZ decontamination.",
        "Decontamination has been enabled.",
    )
}

fn decont_force(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    decont_set(
        sender,
        ctx,
        Status::Forced,
        (Status::Disabled, "Decontamination is currently disabled."),
        "forced the LCZ decontamination to begin.",
        "Decontamination has begun.",
    )
}

/// PB1 DecontaminationSetTimeCommand assigns actual elapsed seconds, not an offset.
fn decont_set_time(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ROUND_EVENTS) {
        return (false, e);
    }
    if decont_override(ctx) == Some(Status::Disabled) {
        return (false, "Decontamination is currently disabled.".to_owned());
    }
    let [argument] = args else {
        return (false, "Invalid time.".to_owned());
    };
    let Some(elapsed) = parse_float(argument) else {
        return (false, "Invalid time.".to_owned());
    };
    if !ctx
        .session
        .set_decontamination_elapsed(elapsed, ctx.server, ctx.now)
    {
        return (false, "LCZ decontamination is not available.".to_owned());
    }
    (
        true,
        format!(
            "Set the elapsed time to: {} seconds.",
            crate::admin::text::format_float(elapsed)
        ),
    )
}

fn decont_status(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ROUND_EVENTS) {
        return (false, e);
    }
    let state = if decont_override(ctx) == Some(Status::Disabled) {
        "DISABLED"
    } else {
        "ENABLED"
    };
    (true, format!("Decontamination is {state}."))
}

/// `BroadcastCommandBase.IsValidDuration`: a `ushort` above 0.
fn broadcast_duration(text: &str) -> Option<u16> {
    text.parse::<u16>().ok().filter(|t| *t > 0)
}

/// `BroadcastCommandBase.HasInputFlag`: a flag name (not digits) when there are enough
/// arguments for it.
fn broadcast_flag(text: &str, argument_count: usize) -> Option<u8> {
    // RAUtils.IsDigit: ^(\d*\.?\d*)$
    let digits = text.chars().filter(|c| *c == '.').count() <= 1
        && text.chars().all(|c| c.is_ascii_digit() || c == '.');
    if digits || argument_count < 3 {
        return None;
    }
    broadcast::flags::ALL
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case(text))
        .map(|(v, _)| *v)
}

fn flag_name(flag: u8) -> &'static str {
    broadcast::flags::ALL
        .iter()
        .find(|(v, _)| *v == flag)
        .map_or("Normal", |(_, n)| n)
}

fn broadcast_usage(name: &str) -> String {
    let def = commands()
        .into_iter()
        .map(|e| e.def)
        .find(|c| c.name == name)
        .expect("broadcast command");
    format!("{name} {}", def.display_usage())
}

/// `BroadcastCommand`.
fn broadcast_all(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::BROADCASTING) {
        return (false, e);
    }
    if args.len() < 2 {
        return (
            false,
            format!(
                "To execute this command provide at least 2 arguments!\nUsage: {}",
                broadcast_usage("broadcast")
            ),
        );
    }
    let Some(time) = broadcast_duration(args[0]) else {
        return (
            false,
            format!(
                "Invalid argument for duration: {} Usage: {}",
                args[0],
                broadcast_usage("broadcast")
            ),
        );
    };
    let flag = broadcast_flag(args[1], args.len());
    let text = format_arguments(args, if flag.is_some() { 2 } else { 1 });
    let flag = flag.unwrap_or(broadcast::flags::NORMAL);
    broadcast::rpc_add_element(ctx, &text, time, flag);
    let log = format!(
        "{} broadcast text \"{text}\". Duration: {} seconds. Broadcast Flag: {}.",
        ctx.log_name(sender),
        args[0],
        flag_name(flag)
    );
    game_changing(ctx, &log);
    (true, "Global broadcast sent.".to_owned())
}

/// `PlayerBroadcastCommand`.
fn broadcast_players(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::BROADCASTING) {
        return (false, e);
    }
    let usage = broadcast_usage("playerbroadcast");
    if args.len() < 2 {
        return (
            false,
            format!("To execute this command provide at least 2 arguments!\nUsage: {usage}"),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    let rest = t.rest.unwrap_or_default();
    if rest.len() < 2 {
        return (
            false,
            format!("To execute this command provide at least 3 arguments!\nUsage: {usage}"),
        );
    }
    let Some(time) = broadcast_duration(&rest[0]) else {
        return (
            false,
            format!("Invalid argument for duration: {} Usage: {usage}", rest[0]),
        );
    };
    let flag = broadcast_flag(&rest[1], rest.len());
    let words: Vec<&str> = rest[1..].iter().map(String::as_str).collect();
    let text = format_arguments(&words, usize::from(flag.is_some()));
    let flag = flag.unwrap_or(broadcast::flags::NORMAL);
    let mut names = Vec::new();
    for target in &t.players {
        names.push(ctx.logged_name(*target));
        broadcast::target_add_element(ctx, *target, &text, time, flag);
    }
    let log = format!(
        "{} broadcast text \"{text}\" to {} players. Duration: {time} seconds. Affected players: {}. Broadcast Flag: {}.",
        ctx.log_name(sender),
        names.len(),
        names.join(", "),
        flag_name(flag)
    );
    game_changing(ctx, &log);
    (true, format!("Broadcast sent to {} players.", names.len()))
}

/// `ClearBroadcastCommand`.
fn clear_broadcasts(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::BROADCASTING) {
        return (false, e);
    }
    let text = format!("{} cleared all broadcasts.", ctx.log_name(sender));
    game_changing(ctx, &text);
    broadcast::rpc_clear_elements(ctx);
    (true, "All broadcasts cleared.".to_owned())
}

/// `BaseDoorCommand`'s door selection: `*` every named door, `!*` every unnamed door, `**`
/// every door, otherwise `name.name` (case-insensitive). Returns the doors and the names
/// (with the wildcard first) for the response.
fn select_doors(doors: &[DoorInfo], query: &str) -> (Vec<(u32, usize)>, Vec<String>) {
    let text = query.to_uppercase();
    let wanted: Vec<&str> = text.split('.').collect();
    let mut names = Vec::new();
    if matches!(text.as_str(), "*" | "!*" | "**") {
        names.push(text.clone());
    }
    let mut keys = Vec::new();
    for d in doors {
        let named = d.main && d.name.is_some();
        match text.as_str() {
            "*" if !named => continue,
            "!*" if d.name.is_some() => continue,
            "*" | "!*" | "**" => {}
            _ => {
                let Some(name) = d
                    .name
                    .as_ref()
                    .filter(|n| d.main && wanted.iter().any(|w| w.eq_ignore_ascii_case(n)))
                else {
                    continue;
                };
                names.push(name.clone());
            }
        }
        keys.push((d.net_id, d.component));
    }
    (keys, names)
}

/// `BaseDoorCommand.Execute` with the action for each door found.
fn door_command(
    name: &str,
    args: &[&str],
    sender: &Sender,
    ctx: &mut Ctx,
    action: fn(&mut Ctx, (u32, usize)),
) -> Outcome {
    door_command_filtered(name, args, sender, ctx, true, action)
}

/// `BaseDoorCommand.Execute` with `AllowNonDamageableTargets == false`.
fn door_command_filtered(
    name: &str,
    args: &[&str],
    sender: &Sender,
    ctx: &mut Ctx,
    allow_non_damageable: bool,
    action: fn(&mut Ctx, (u32, usize)),
) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    let Some(first) = args.first() else {
        return (
            false,
            format!(
                "To execute this command provide at least 1 argument!\nUsage: {name} [Door Name] "
            ),
        );
    };
    if first.is_empty() {
        return (false, "Please specify a door first.".to_owned());
    }
    let mut doors = ctx.doors.ra_doors(ctx.world);
    if !allow_non_damageable {
        doors.retain(|d| d.damageable);
    }
    let (keys, names) = select_doors(&doors, first);
    if keys.is_empty() {
        return (
            false,
            format!(
                "Can't find any door(s) using \"{}\".",
                first.to_uppercase().replace('.', ", ")
            ),
        );
    }
    for key in keys {
        action(ctx, key);
    }
    let list = names.join(", ");
    let text = format!(
        "{} ran {name} on the following door(s): {list}",
        ctx.log_name(sender)
    );
    game_changing(ctx, &text);
    (true, format!("Affected the following door(s): {list}"))
}

fn open_door(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    door_command("open", args, sender, ctx, |ctx, key| {
        ctx.doors.set_component_open(ctx.world, key, true)
    })
}

/// `DestroyDoorCommand`: `ServerDamage(65535, DoorDamageType.ServerCommand)`.
fn destroy_door(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    door_command_filtered("destroy", args, sender, ctx, false, |ctx, key| {
        ctx.doors.apply_damage(
            ctx.world,
            key.0,
            key.1,
            65535.0,
            crate::doors::damage_type::SERVER_COMMAND,
        );
    })
}

/// `RepairDoorCommand`.
fn repair_door(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    door_command_filtered("repair", args, sender, ctx, false, |ctx, key| {
        ctx.doors.repair(ctx.world, key.0, key.1);
    })
}

/// `LockdownCommand`: locks every door (optionally in one zone), or unlocks them with a
/// duration of -1.
fn lockdown(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    let mut filter = zone::NONE;
    if let Some(arg) = args.first() {
        match parse_zone(arg) {
            Some(z) => filter = z,
            None => return (false, "Specified zone is invalid.".to_owned()),
        }
    }
    let mut duration = 0.0;
    if let Some(arg) = args.get(1) {
        match parse_float(arg) {
            Some(d) => duration = d,
            None => return (false, "Specified duration is invalid.".to_owned()),
        }
    }
    let shown = crate::admin::text::format_float(duration);
    let text = format!(
        "{} has locked down the facility (Filter: {}){}",
        ctx.log_name(sender),
        zone_name(filter),
        if duration == 0.0 {
            String::new()
        } else {
            format!("for {shown} seconds.")
        }
    );
    game_changing(ctx, &text);
    if ctx.session.round_summary_active() {
        return (true, String::new());
    }
    let zone_filter = (filter != zone::NONE).then_some(filter);
    let do_lock = duration != -1.0;
    ctx.session
        .set_lockdown(ctx.world, ctx.doors, zone_filter, do_lock);
    ctx.session
        .schedule_lockdown_unlock(zone_filter, duration, ctx.now);
    let suffix = if duration == 0.0 {
        String::new()
    } else {
        format!(" for {shown} seconds")
    };
    let response = if filter == zone::NONE {
        format!("Locked down the facility{suffix}.")
    } else {
        format!("Locked down {}{suffix}.", zone_name(filter))
    };
    (true, response)
}

fn close_door(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    door_command("close", args, sender, ctx, |ctx, key| {
        ctx.doors.set_component_open(ctx.world, key, false)
    })
}

fn lock_door(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    door_command("lock", args, sender, ctx, |ctx, key| {
        ctx.doors
            .change_component_lock(ctx.world, key, lock::ADMIN_COMMAND, true)
    })
}

fn unlock_door(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    door_command("unlock", args, sender, ctx, |ctx, key| {
        ctx.doors
            .change_component_lock(ctx.world, key, lock::ADMIN_COMMAND, false)
    })
}

/// `DoorsListCommand`: named doors with their state, sorted.
fn doors_list(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    let mut lines: Vec<String> = ctx
        .doors
        .ra_doors(ctx.world)
        .into_iter()
        .filter(|d| d.main)
        .filter_map(|d| {
            let name = d.name.clone().filter(|n| !n.is_empty())?;
            Some(format!(
                "{name} - {}{}{}",
                if d.open {
                    "<color=green>OPENED</color>"
                } else {
                    "<color=orange>CLOSED</color>"
                },
                if d.locks > 0 {
                    " <color=red>[LOCKED]</color>"
                } else {
                    ""
                },
                if d.card_required {
                    " <color=blue>[CARD REQUIRED]</color>"
                } else {
                    ""
                }
            ))
        })
        .collect();
    lines.sort();
    (
        true,
        format!("List of named doors in the facility:\n{}", lines.join("\n")),
    )
}

/// `ElevatorCommand`: the parent of `list`/`lock`/`send`/`teleport`/`unlock`.
fn elevator(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    elevator_subcommands().execute_parent(args, sender, ctx, |_, _, _| {
        (
            false,
            "Please specify a valid subcommand!\n- elevator list [\"detailed\"]\n- elevator lock <Elevator ID / \"all\"> <level / \"dynamic\" (optional)>\n- elevator send <Elevator ID / \"all\"> [level ID]\n- elevator teleport <Elevator ID> <Target Players> [\"inside\"/level ID/\"outside\"]\n- elevator unlock <Elevator ID / \"all\"> <level (optional)>\n".to_owned(),
        )
    })
}

fn elevator_subcommands() -> Registry {
    Registry::of([
        CommandDef::new("list", "Lists all elevators.", elevator_list).aliases(&[
            "ls",
            "lst",
            "elevators",
            "lifts",
            "els",
            "elevs",
        ]),
        CommandDef::new("lock", "Locks an elevator.", elevator_lock).aliases(&["l", "lck"]),
        CommandDef::new("send", "Sends an elevator.", elevator_send).aliases(&["s", "snd"]),
        CommandDef::new("teleport", "Teleports to an elevator.", elevator_teleport)
            .aliases(&["t", "tp", "goto", "tele"]),
        CommandDef::new("unlock", "Unlocks an elevator.", elevator_unlock)
            .aliases(&["u", "ul", "ulck"]),
    ])
}

/// `ElevatorListCommand`.
fn elevator_list(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    let detailed = args.first().is_some_and(|a| {
        a.eq_ignore_ascii_case("detailed")
            || a.eq_ignore_ascii_case("d")
            || a.eq_ignore_ascii_case("det")
    });
    let mut out = "Detected the following elevators:".to_owned();
    for group in crate::elevators::group::ALL {
        out.push_str("\n- ");
        out.push_str(&elevator_description(ctx, group, detailed));
    }
    (true, out)
}

// PB1's Mathf.Round delegates to Math.Round (nearest even at the midpoint).
fn elevator_level_text(level: usize, height: f32) -> String {
    format!("\n-   Level {level} at height {}", height.round_ties_even())
}

/// `ElevatorListCommand.AppendElevatorData`.
fn elevator_description(ctx: &Ctx, group: i32, detailed: bool) -> String {
    use crate::elevators::group_name;
    let name = group_name(group);
    if !ctx.session.elevators().has_chamber(group) {
        return format!("Elevator \"{name}\" does not exist.");
    }
    let doors = ctx.session.elevators().group_doors(group);
    if doors.is_empty() {
        return format!("Elevator \"{name}\" has 0 levels.");
    }
    let mut out = format!("Elevator \"{name}\" has {} levels. Currently ", doors.len());
    let at = doors.iter().position(|&(net_id, _)| {
        ctx.doors
            .target_states(ctx.world, net_id)
            .into_iter()
            .any(|open| open)
    });
    match at {
        Some(level) => out.push_str(&format!("at level {level}")),
        None => out.push_str("in transit"),
    }
    let locks: Vec<u16> = doors
        .iter()
        .map(|&(net_id, _)| ctx.doors.locks(ctx.world, net_id))
        .collect();
    let all = locks.iter().fold(u16::MAX, |a, b| a & b);
    let any = locks.iter().fold(0, |a, b| a | b);
    let admin = crate::doors::lock::ADMIN_COMMAND;
    let mut fully_locked = false;
    if ctx.session.elevators().dynamic_lock(group) == Some(true) {
        out.push_str(" and dynamic administrative lock is active");
    } else if all & admin != 0 {
        out.push_str(" and administratively locked");
        fully_locked = true;
    } else if any & admin != 0 {
        out.push_str(" and PARTIALLY administratively locked");
    } else if all != 0 {
        out.push_str(" and locked");
        fully_locked = true;
    } else if any != 0 {
        out.push_str(" and PARTIALLY locked");
    }
    out.push('.');
    if !detailed {
        return out;
    }
    for (level, &(net_id, position)) in doors.iter().enumerate() {
        out.push_str(&elevator_level_text(level, position[1]));
        if let Some(room) = ctx.doors.room(net_id)
            && let Some(name) = ctx.session.room_name(room)
        {
            out.push_str(&format!(
                " (room: \"{}\")",
                super::gameplay::room_name_label(ctx.schema, name)
            ));
        }
        let door_locks = ctx.doors.locks(ctx.world, net_id);
        if door_locks != 0 && !fully_locked {
            out.push_str(if door_locks & admin != 0 {
                " (administratively locked)"
            } else {
                " (locked)"
            });
        }
    }
    out.push('\n');
    out
}

/// `ElevatorLockCommand`.
fn elevator_lock(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    let level = match args.len() {
        1 => Some(-1),
        2 if args[1].eq_ignore_ascii_case("d") || args[1].eq_ignore_ascii_case("dynamic") => {
            Some(-2)
        }
        2 => args[1].parse::<i32>().ok().filter(|&v| v >= 0),
        _ => None,
    };
    let Some(level) = level else {
        return (
            false,
            "Syntax error: elevator lock <Elevator ID / \"all\"> <level / \"dynamic\" (optional)>"
                .to_owned(),
        );
    };
    elevator_set_lock(ctx, sender, args[0], true, level)
}

/// `ElevatorUnlockCommand`.
fn elevator_unlock(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    let level = match args.len() {
        1 => Some(-1),
        2 => args[1].parse::<i32>().ok().filter(|&v| v >= 0),
        _ => None,
    };
    let Some(level) = level else {
        return (
            false,
            "Syntax error: elevator unlock <Elevator ID / \"all\"> <level (optional)>".to_owned(),
        );
    };
    elevator_set_lock(ctx, sender, args[0], false, level)
}

/// `ElevatorLockCommand.TrySetLock`: one group, or every group for `all`/`*`.
fn elevator_set_lock(
    ctx: &mut Ctx,
    sender: &Sender,
    id: &str,
    locked: bool,
    level: i32,
) -> Outcome {
    use crate::elevators::{group::ALL, group_name};
    let all = id.eq_ignore_ascii_case("all") || id == "*";
    if !all {
        let Some(group) = crate::elevators::parse_group(id) else {
            return (false, format!("Elevator \"{id}\" not found."));
        };
        if !elevator_set_lock_group(ctx, sender, group, locked, level) {
            return (
                false,
                format!(
                    "Could not update lock status for elevator \"{}\".",
                    group_name(group)
                ),
            );
        }
        return (
            true,
            format!(
                "Elevator \"{}\" has been {}.",
                group_name(group),
                if locked { "locked" } else { "unlocked" }
            ),
        );
    }
    let mut out = String::new();
    let mut success = true;
    for group in ALL {
        if elevator_set_lock_group(ctx, sender, group, locked, level) {
            out.push_str(&format!(
                "Elevator \"{}\" has been {}.\n",
                group_name(group),
                if locked { "locked" } else { "unlocked" }
            ));
        } else {
            success = false;
            out.push_str(&format!(
                "Could not update lock status for elevator \"{}\".\n",
                group_name(group)
            ));
        }
    }
    (success, out)
}

/// `ElevatorLockCommand.SetLock`.
fn elevator_set_lock_group(
    ctx: &mut Ctx,
    sender: &Sender,
    group: i32,
    lock: bool,
    level: i32,
) -> bool {
    use crate::elevators::group_name;
    if level < -2 || !ctx.session.elevators().has_chamber(group) {
        return false;
    }
    let admin = crate::doors::lock::ADMIN_COMMAND;
    let doors = ctx.session.elevators().group_doors(group);
    match level {
        -1 => {
            if ctx.session.elevators().dynamic_lock(group) == Some(true) {
                elevator_log(
                    ctx,
                    sender,
                    format!("disabled dynamic lock for elevator {}.", group_name(group)),
                );
                ctx.session
                    .set_elevator_dynamic_lock(ctx.world, ctx.doors, group, false);
                if !lock {
                    return true;
                }
            }
            let states: Vec<bool> = doors
                .iter()
                .map(|&(net_id, _)| ctx.doors.locks(ctx.world, net_id) & admin != 0)
                .collect();
            if lock && states.iter().all(|&s| s) {
                return true;
            }
            if !lock && states.iter().all(|&s| !s) {
                return true;
            }
            elevator_log(
                ctx,
                sender,
                format!(
                    "{} elevator {}.",
                    if lock { "locked" } else { "unlocked" },
                    group_name(group)
                ),
            );
            for (net_id, _) in doors {
                ctx.doors.change_lock(ctx.world, net_id, admin, lock);
            }
            true
        }
        -2 => {
            if ctx.session.elevators().dynamic_lock(group) == Some(true) {
                return false;
            }
            elevator_log(
                ctx,
                sender,
                format!("enabled dynamic lock for elevator {}.", group_name(group)),
            );
            ctx.session
                .set_elevator_dynamic_lock(ctx.world, ctx.doors, group, true);
            true
        }
        _ => {
            let level = level as usize;
            let Some(&(net_id, _)) = doors.get(level) else {
                return false;
            };
            let locked = ctx.doors.locks(ctx.world, net_id) & admin != 0;
            if locked == lock {
                return true;
            }
            elevator_log(
                ctx,
                sender,
                format!(
                    "{} level {} of elevator {}.",
                    if lock { "locked" } else { "unlocked" },
                    level,
                    group_name(group)
                ),
            );
            if ctx.session.elevators().dynamic_lock(group) == Some(true) {
                elevator_log(
                    ctx,
                    sender,
                    format!("disabled dynamic lock for elevator {}.", group_name(group)),
                );
                ctx.session
                    .set_elevator_dynamic_lock(ctx.world, ctx.doors, group, false);
            }
            ctx.doors.change_lock(ctx.world, net_id, admin, lock);
            true
        }
    }
}

/// `ElevatorSendCommand`.
fn elevator_send(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::FACILITY_MANAGEMENT) {
        return (false, e);
    }
    if args.is_empty() || args.len() > 2 {
        return (
            false,
            "Syntax error: elevator send <Elevator ID / \"all\"> [level]".to_owned(),
        );
    }
    let all = args[0].eq_ignore_ascii_case("all") || args[0] == "*";
    let level = match args.get(1) {
        Some(text) => match text.parse::<i32>() {
            Ok(level) if level >= 0 => level,
            _ => return (false, "Level must be a nonnegative integer.".to_owned()),
        },
        None => -1,
    };
    if !all {
        let Some(group) = crate::elevators::parse_group(args[0]) else {
            return (false, format!("Elevator \"{}\" not found.", args[0]));
        };
        return elevator_send_group(ctx, sender, group, level);
    }
    let mut out = String::new();
    let mut success = true;
    for group in crate::elevators::group::ALL {
        let (ok, text) = elevator_send_group(ctx, sender, group, -1);
        success &= ok;
        out.push_str(&text);
        out.push('\n');
    }
    (success, out)
}

/// `ElevatorSendCommand.SendElevator`.
fn elevator_send_group(ctx: &mut Ctx, sender: &Sender, group: i32, level: i32) -> Outcome {
    use crate::elevators::group_name;
    let name = group_name(group);
    let levels = ctx.session.elevators().level_count(group);
    if levels == 0 {
        return (
            false,
            format!("No doors for \"{name}\" could not be found in the Facility."),
        );
    }
    if !ctx.session.elevators().has_chamber(group) {
        return (
            false,
            format!("Chamber for elevator \"{name}\" is not spawned."),
        );
    }
    let level = if level == -1 {
        ctx.session
            .elevators()
            .next_level(group)
            .unwrap_or_default() as i32
    } else if level as usize >= levels {
        return (
            false,
            format!("Elevator \"{name}\" does not have a level {level}."),
        );
    } else {
        level
    };
    ctx.session
        .set_elevator_destination(group, level as usize, true, ctx.world);
    elevator_log(
        ctx,
        sender,
        format!("sent elevator {name} to level {level}."),
    );
    (
        true,
        format!("Elevator \"{name}\" has been sent to level {level}."),
    )
}

/// `ElevatorTeleportCommand`.
fn elevator_teleport(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    use crate::elevators::group_name;
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.len() < 2 {
        return (
            false,
            "Syntax error: elevator teleport <Elevator ID> <Target Players> [\"inside\"/level ID/\"outside\"]".to_owned(),
        );
    }
    let Some(group) = crate::elevators::parse_group(args[0]) else {
        return (false, format!("Elevator \"{}\" not found.", args[0]));
    };
    let name = group_name(group);
    if !ctx.session.elevators().has_chamber(group) {
        return (
            false,
            format!("Elevator \"{name}\" could not be found in the Facility."),
        );
    }
    let levels = ctx.session.elevators().level_count(group);
    let t = targets::process(ctx, args, 1, false);
    if t.players.is_empty() {
        return (false, "No players have been selected.".to_owned());
    }
    let index = ctx.session.elevators().chamber_index(group);
    let mut position = index
        .and_then(|i| ctx.session.elevators().chamber(i))
        .map_or([0.0; 3], |(_, p)| p);
    position[1] += 0.8;
    let mut place = "inside".to_owned();
    if let Some(arg) = t.rest.as_ref().and_then(|r| r.first()) {
        let lower = arg.to_lowercase();
        match lower.as_str() {
            "o" | "out" | "outside" => {
                let net_id = index
                    .and_then(|i| ctx.session.elevators().chamber(i))
                    .map(|(net_id, _)| net_id);
                if let Some(door) = net_id.and_then(|net_id| {
                    ctx.doors
                        .ra_doors(ctx.world)
                        .into_iter()
                        .find(|d| d.net_id == net_id && d.main)
                }) {
                    position = safe_door_position(ctx, &door);
                }
                place = "outside".to_owned();
            }
            "i" | "in" | "ins" | "inside" => {}
            _ => {
                let Ok(level) = arg.parse::<i32>() else {
                    return (false, format!("Invalid level ID: {arg}"));
                };
                if level < 0 || level as usize >= levels {
                    return (
                        false,
                        format!("Selected elevator doesn't have level {arg}."),
                    );
                }
                let net_id = ctx
                    .session
                    .elevators()
                    .group_doors(group)
                    .get(level as usize)
                    .map(|&(net_id, _)| net_id);
                if let Some(door) = net_id.and_then(|net_id| {
                    ctx.doors
                        .ra_doors(ctx.world)
                        .into_iter()
                        .find(|d| d.net_id == net_id && d.main)
                }) {
                    position = safe_door_position(ctx, &door);
                }
                place = format!("level {level}");
            }
        }
    }
    let mut names = Vec::new();
    for target in t.players {
        if ctx.session.teleport(target, position, ctx.server, ctx.now) {
            names.push(ctx.logged_name(target));
        }
    }
    if !names.is_empty() {
        let text = format!(
            "{} teleported player{}{} to elevator {name} ({place}).",
            ctx.log_name(sender),
            if names.len() == 1 { " " } else { "s " },
            names.join(", ")
        );
        game_changing(ctx, &text);
    }
    (
        true,
        format!(
            "Done! The request affected {} player{}",
            names.len(),
            if names.len() == 1 { "!" } else { "s!" }
        ),
    )
}

/// `ServerLogs` line of the elevator subcommands (`{LogName} ...`).
fn elevator_log(ctx: &mut Ctx, sender: &Sender, text: String) {
    let line = format!("{} {text}", ctx.log_name(sender));
    game_changing(ctx, &line);
}

/// `DoorTPCommand.EnsurePositionSafety`: one metre above the door, stepped forward until a
/// 0.35 m sphere is clear of what blocks players.
fn safe_door_position(ctx: &Ctx, door: &DoorInfo) -> [f32; 3] {
    const RADIUS: f32 = 0.35;
    let mut p = [door.position[0], door.position[1] + 1.0, door.position[2]];
    let Some(physics) = ctx.session.physics() else {
        return p;
    };
    let layers = &physics.layers();
    let mask = layers
        .index("Player")
        .map_or(layers.mask(&["Default"]), |l| layers.colliding_with(l));
    // The C# loops without a limit; a door buried in geometry would hang it.
    for _ in 0..64 {
        if !physics.check_sphere(p, RADIUS, mask) {
            break;
        }
        for (k, f) in door.forward.iter().enumerate() {
            p[k] += f * RADIUS;
        }
    }
    p
}

/// `DoorTPCommand`.
fn door_tp(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    if args.len() < 2 {
        return (
            false,
            "To execute this command provide at least 2 arguments!\nUsage: doortp [PlayerIDs/PlayerNames] [Door Name]  [Door name]".to_owned(),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    let Some(arg) = t
        .rest
        .as_ref()
        .and_then(|r| r.first())
        .filter(|a| !a.is_empty())
        .cloned()
    else {
        return (false, "Invalid door name provided.".to_owned());
    };
    let name = arg.split('.').next().unwrap_or_default().to_uppercase();
    let doors = ctx.doors.ra_doors(ctx.world);
    let Some(door) = doors.iter().find(|d| {
        d.main
            && d.name
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(&name))
    }) else {
        return (false, format!("Can't find door {name}."));
    };
    let position = safe_door_position(ctx, door);
    let mut names = Vec::new();
    for target in t.players {
        if ctx.session.teleport(target, position, ctx.server, ctx.now) {
            names.push(ctx.logged_name(target));
        }
    }
    if !names.is_empty() {
        let text = format!(
            "{} teleported player{}{} to door {}.",
            ctx.log_name(sender),
            if names.len() == 1 { " " } else { "s " },
            names.join(", "),
            arg.trim_end_matches('.')
        );
        game_changing(ctx, &text);
    }
    let n = names.len();
    (
        true,
        format!(
            "Done! The request affected {n} player{}",
            if n == 1 { "!" } else { "s!" }
        ),
    )
}

fn wave_subcommands() -> Registry {
    Registry::of([
        CommandDef::new(
            "debug",
            "Prints all the possible information about a wave.",
            wave_debug,
        )
        .aliases(&["get", "gt", "g"]),
        CommandDef::new(
            "forcepause",
            "Pauses the wave's timer by force. Preventing it from counting down.",
            wave_force_pause,
        )
        .aliases(&["pauseforce"]),
        CommandDef::new(
            "list",
            "Prints all the currently existing waves.",
            wave_list,
        )
        .aliases(&["lst", "ls", "l"]),
        CommandDef::new("set", "Sets the value of the specified flag.", wave_set)
            .aliases(&["st", "s"]),
        CommandDef::new("spawn", "Sets the value of the specified flag.", wave_spawn)
            .aliases(&["sp", "fs", "force"]),
    ])
}

/// `WaveCommand`.
fn wave(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    wave_subcommands().execute_parent(args, sender, ctx, |_, _, _| {
        (
            false,
            "Unknown subcommand.\nUsage: wave [set/get/list/spawn] [<wave>] [[type] [value]] ."
                .to_owned(),
        )
    })
}

/// `TargetWaveCommandBase.TranslateWaveName` + the `WaveManager.Waves` class names.
const WAVES: [(Wave, &str, &[&str]); 4] = [
    (
        Wave::Ntf,
        "NtfSpawnWave",
        &["NTF", "MTF", "MobileTaskForces", "NineTailedFox"],
    ),
    (
        Wave::Chaos,
        "ChaosSpawnWave",
        &["CI", "Chaos", "ChaosInsurgency"],
    ),
    (
        Wave::NtfMini,
        "NtfMiniWave",
        &["NTFMini", "MTFMini", "MiniMTF", "MiniNTF"],
    ),
    (
        Wave::ChaosMini,
        "ChaosMiniWave",
        &["ChaosMini", "CIMini", "MiniCI", "MiniChaos"],
    ),
];

fn parse_wave(text: &str) -> Option<(Wave, &'static str)> {
    WAVES
        .iter()
        .find(|(_, class, aliases)| {
            class.eq_ignore_ascii_case(text) || aliases.iter().any(|a| a.eq_ignore_ascii_case(text))
        })
        .map(|(w, class, _)| (*w, *class))
}

/// `WaveListCommand`.
fn wave_list(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::RESPAWN_EVENTS) {
        return (false, e);
    }
    let mut response = "These are all the existing waves:".to_owned();
    for (_, class, _) in WAVES {
        response.push_str("\n- ");
        response.push_str(class);
    }
    (true, response)
}

/// `WaveForcePauseCommand`.
fn wave_force_pause(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::RESPAWN_EVENTS) {
        return (false, e);
    }
    let Some((wave, class)) = args.first().and_then(|name| parse_wave(name)) else {
        return (false, "Specified wave not found".to_owned());
    };
    let paused = if let Some(value) = args.get(1) {
        let Some(parsed) = parse_bool(value) else {
            return (
                false,
                "Unable to parse boolean value of the pause status".to_owned(),
            );
        };
        parsed
    } else {
        !ctx.session.wave_force_paused(wave)
    };
    ctx.session
        .set_wave_force_paused(wave, paused, ctx.server, ctx.now);
    let status = if paused {
        "now paused"
    } else {
        "no longer paused"
    };
    let text = format!(
        "{} set {class}'s wave timer to {status}.",
        ctx.log_name(sender)
    );
    game_changing(ctx, &text);
    (true, format!("Wave {class} timer is {status}."))
}

fn wave_syntax(context: &str) -> String {
    format!("{context}. The correct syntax is \"wave spawn <wave> [forceSpawn? (true/false)]")
}

/// `WaveSpawnCommand`: `WaveManager.InitiateRespawn`. Spawning at once (`true`) is not
/// ported.
fn wave_spawn(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::RESPAWN_EVENTS) {
        return (false, e);
    }
    let Some(first) = args.first() else {
        return (false, wave_syntax("Not enough arguments"));
    };
    let force = args.get(1).is_some_and(|a| a.eq_ignore_ascii_case("true"));
    let Some((wave, class)) = parse_wave(first) else {
        return (false, wave_syntax("No wave was found"));
    };
    if force {
        let ready: Vec<_> = ctx
            .target_connections()
            .into_iter()
            .map(|c| (c, ctx.auth.user_id(c).unwrap_or_default().to_owned()))
            .collect();
        ctx.session
            .force_spawn_wave_with_doors(wave, ctx.players, ctx.world, ctx.server, &ready, ctx.now, Some(ctx.doors));
        let text = format!("{} force spawned {class}.", ctx.log_name(sender));
        game_changing(ctx, &text);
        return (
            true,
            format!("Action completed, {class} was force spawned."),
        );
    }
    ctx.session.force_wave(wave);
    let text = format!("{} spawned {class}.", ctx.log_name(sender));
    game_changing(ctx, &text);
    (true, format!("Action completed, {class} was spawned."))
}

/// `WaveDebugCommand` matches the class name as a case-insensitive substring.
fn wave_debug(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::RESPAWN_EVENTS) {
        return (false, e);
    }
    let Some(text) = args.first() else {
        return (
            false,
            "You must specify a wave to get the information from.".to_owned(),
        );
    };
    let needle = text.to_ascii_lowercase();
    let mut response = String::new();
    for (wave, class, _) in WAVES {
        if !class.to_ascii_lowercase().contains(&needle) {
            continue;
        }
        if !response.is_empty() {
            response.push_str("\n\n");
        }
        response.push_str(&wave_debug_string(ctx, wave, class));
    }
    let log = format!(
        "{} requested information about {text}.",
        ctx.log_name(sender)
    );
    game_changing(ctx, &log);
    (true, response)
}

/// `SpawnableWaveBase.CreateDebugString`, including its missing closing tag on the ready line.
fn wave_debug_string(ctx: &Ctx, wave: Wave, class: &str) -> String {
    // `Type.GetInterfaces` lists the base class interfaces first, then the declared ones.
    let interfaces: &[&str] = if wave.is_mini() {
        &[
            "IMiniWave",
            "ILimitedWave",
            "IAnimatedWave",
            "IAnnouncedWave",
        ]
    } else {
        &["IAnimatedWave", "ILimitedWave", "IAnnouncedWave"]
    };
    let d = ctx.session.wave_debug(wave, ctx.now);
    let mut out = format!("<b>Instance:</b> {class}");
    if !interfaces.is_empty() {
        out.push_str(" (");
        out.push_str(&interfaces.join(", "));
        out.push(')');
    }
    out.push_str(&format!(
        "\n<b>Time Passed:</b> {}",
        csharp_float(d.elapsed as f32)
    ));
    out.push_str(&format!(
        "\n<b>Time Left:</b> {}",
        csharp_float(d.time_left as f32)
    ));
    out.push_str(&format!(
        "\n<b>Spawns after</b> {} <b>seconds.</b>",
        csharp_float(d.interval as f32)
    ));
    out.push_str("\n<b>Timer ");
    if d.paused {
        out.push_str(&format!(
            "<u>IS</u> paused for</b> {}<b>.</b>",
            d.pause_time_left.round_ties_even() as i64
        ));
    } else {
        out.push_str("is <u>NOT</u> paused.</b>");
    }
    out.push_str("\n<b>Wave ");
    if d.enabled {
        if d.ready {
            out.push_str("<u>IS</u> ready to spawn.");
        } else {
            out.push_str("is <u>NOT</u> ready to spawn.</b>");
        }
    } else {
        out.push_str("is <color=red>disabled</color>.");
    }
    out.push_str(&format!("\n<b>Wave Size:</b> {}", d.max_size));
    out.push_str(&format!("\n<b>Wave has</b> {} <b>tokens.</b>", d.tokens));
    out.push_str(&format!(
        "\n<b>Wave starts with</b> {} <b>tokens.</b>",
        d.initial_tokens
    ));
    if !d.mini {
        let faction = if wave.primary() == Wave::Ntf {
            "FoundationStaff"
        } else {
            "FoundationEnemy"
        };
        out.push_str(&format!(
            "\n{faction} <b>has</b> {} <b>points.</b>",
            csharp_float(d.influence)
        ));
    }
    out
}

/// `Single.ToString()` with the default general format ("G7") used by the game's runtime.
fn csharp_float(value: f32) -> String {
    if value.is_nan() {
        return "NaN".to_owned();
    }
    if value.is_infinite() {
        return if value.is_sign_negative() {
            "-Infinity".to_owned()
        } else {
            "Infinity".to_owned()
        };
    }
    if value == 0.0 {
        return "0".to_owned();
    }
    let scientific = format!("{value:.6e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap();
    let exponent: i32 = exponent.parse().unwrap();
    let sign = if mantissa.starts_with('-') { "-" } else { "" };
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
    if !(-4..7).contains(&exponent) {
        let mut fraction = digits[1..].trim_end_matches('0').to_owned();
        if !fraction.is_empty() {
            fraction.insert(0, '.');
        }
        return format!("{sign}{}{fraction}E{exponent:+03}", &digits[..1]);
    }
    let number = if exponent >= 0 {
        let split = exponent as usize + 1;
        let mut whole = digits[..split.min(digits.len())].to_owned();
        if split > digits.len() {
            whole.push_str(&"0".repeat(split - digits.len()));
        }
        let fraction = if split < digits.len() {
            digits[split..].trim_end_matches('0')
        } else {
            ""
        };
        if fraction.is_empty() {
            whole
        } else {
            format!("{whole}.{fraction}")
        }
    } else {
        format!(
            "0.{}",
            format!("{}{}", "0".repeat((-exponent - 1) as usize), digits).trim_end_matches('0')
        )
    };
    format!("{sign}{number}")
}

/// `UpdateMessageFlags` parsed the way `Enum.TryParse` accepts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaveFlag {
    None,
    Timer,
    Pause,
    Trigger,
    Tokens,
    Spawn,
    Max,
    All,
    Other(u8),
}

impl WaveFlag {
    /// `Enum.TryParse<UpdateMessageFlags>(text, ignoreCase: true, out flag)`: names, comma
    /// combinations, decimal and `0x` hexadecimal values are all accepted.
    fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.eq_ignore_ascii_case("influence") {
            return Some(Self::None);
        }
        let mut value = 0u8;
        let mut found = false;
        for token in text.split(',') {
            let token = token.trim();
            let part = Self::parse_single(token)?;
            value |= part.value();
            found = true;
        }
        found.then(|| Self::from_value(value))
    }

    fn parse_single(text: &str) -> Option<Self> {
        for (name, flag) in [
            ("None", Self::None),
            ("Timer", Self::Timer),
            ("Pause", Self::Pause),
            ("Trigger", Self::Trigger),
            ("Tokens", Self::Tokens),
            ("Spawn", Self::Spawn),
            ("Max", Self::Max),
            ("All", Self::All),
        ] {
            if text.eq_ignore_ascii_case(name) {
                return Some(flag);
            }
        }
        let number = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"))
        {
            u8::from_str_radix(hex, 16).ok()?
        } else {
            text.parse::<u8>().ok()?
        };
        Some(Self::from_value(number))
    }

    fn from_value(value: u8) -> Self {
        match value {
            0 => Self::None,
            1 => Self::Timer,
            2 => Self::Pause,
            4 => Self::Trigger,
            8 => Self::Tokens,
            11 => Self::All,
            16 => Self::Spawn,
            32 => Self::Max,
            other => Self::Other(other),
        }
    }

    fn value(self) -> u8 {
        match self {
            Self::None => 0,
            Self::Timer => 1,
            Self::Pause => 2,
            Self::Trigger => 4,
            Self::Tokens => 8,
            Self::Spawn => 16,
            Self::Max => 32,
            Self::All => 11,
            Self::Other(value) => value,
        }
    }

    fn name(self) -> String {
        match self {
            Self::None => "None".to_owned(),
            Self::Timer => "Timer".to_owned(),
            Self::Pause => "Pause".to_owned(),
            Self::Trigger => "Trigger".to_owned(),
            Self::Tokens => "Tokens".to_owned(),
            Self::Spawn => "Spawn".to_owned(),
            Self::Max => "Max".to_owned(),
            Self::All => "All".to_owned(),
            Self::Other(value) => value.to_string(),
        }
    }

    fn has_action(self) -> bool {
        matches!(
            self,
            Self::None | Self::Timer | Self::Pause | Self::Trigger | Self::Tokens
        )
    }
}

fn wave_set_syntax(context: &str) -> String {
    let mut out = format!(
        "{context}. The correct syntax is \"wave set <wave> <flag> <value>\". Available flags:"
    );
    for flag in ["Pause", "Timer", "Tokens", "Trigger", "None"] {
        out.push_str("\n- ");
        out.push_str(flag);
    }
    out
}

/// `WaveSetCommand`: pause, timer, tokens, animation trigger and faction influence.
fn wave_set(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::RESPAWN_EVENTS) {
        return (false, e);
    }
    if args.len() <= 2 {
        return (false, wave_set_syntax("Not enough arguments"));
    }
    let Some(flag) = WaveFlag::parse(args[1]) else {
        return (false, wave_set_syntax("Specified flag does not exist"));
    };
    if !flag.has_action() {
        return (
            false,
            wave_set_syntax("Specified flag has no specified action"),
        );
    }
    let Some((wave, class)) = parse_wave(args[0]) else {
        return (false, wave_set_syntax("No wave was found"));
    };
    let value = args[2];
    let relative = value.starts_with('+') || value.starts_with('-');
    let applied = match flag {
        WaveFlag::Timer => parse_float_any(value).is_some_and(|seconds| {
            ctx.session
                .set_wave_timer(wave, f64::from(seconds), relative, ctx.server, ctx.now);
            true
        }),
        WaveFlag::Pause => parse_float_any(value).is_some_and(|seconds| {
            ctx.session
                .set_wave_pause(wave, f64::from(seconds), ctx.server, ctx.now);
            true
        }),
        WaveFlag::Tokens => value.trim().parse::<i32>().ok().is_some_and(|tokens| {
            ctx.session
                .set_wave_tokens(wave, tokens, relative, ctx.server, ctx.now);
            true
        }),
        WaveFlag::Trigger => {
            ctx.session
                .trigger_wave_animation(wave, ctx.world, ctx.server, ctx.now);
            true
        }
        WaveFlag::None => parse_float_any(value).is_some_and(|influence| {
            ctx.session
                .set_wave_influence(wave, influence, relative, ctx.server, ctx.now);
            true
        }),
        WaveFlag::Spawn | WaveFlag::Max | WaveFlag::All | WaveFlag::Other(_) => false,
    };
    if !applied {
        return (false, wave_set_syntax("No wave was found"));
    }
    let flag = flag.name();
    let log = format!("{} set {class}'s {flag} to {value}.", ctx.log_name(sender));
    game_changing(ctx, &log);
    (true, format!("Set {class}'s {flag} to {value}."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn door(net_id: u32, name: Option<&str>, main: bool) -> DoorInfo {
        DoorInfo {
            net_id,
            component: 0,
            name: name.map(str::to_owned),
            main,
            open: false,
            locks: 0,
            card_required: false,
            position: [0.0; 3],
            forward: [0.0, 0.0, 1.0],
            room: None,
            damageable: true,
        }
    }

    #[test]
    fn pb1_elevator_levels_use_nearest_even_for_signed_midpoints() {
        assert_eq!(elevator_level_text(0, -12.5), "\n-   Level 0 at height -12");
        assert_eq!(elevator_level_text(1, 12.5), "\n-   Level 1 at height 12");
        assert_eq!(elevator_level_text(2, 13.5), "\n-   Level 2 at height 14");
    }

    #[test]
    fn door_selection() {
        let doors = [
            door(1, Some("GATE_A"), true),
            door(2, None, true),
            door(3, Some("LCZ_ARMORY"), true),
            door(3, Some("LCZ_ARMORY"), false),
        ];
        assert_eq!(select_doors(&doors, "*").0.len(), 2);
        assert_eq!(select_doors(&doors, "!*").0, vec![(2, 0)]);
        assert_eq!(select_doors(&doors, "**").0.len(), 4);
        let (keys, names) = select_doors(&doors, "gate_a.lcz_armory");
        assert_eq!(keys.len(), 2);
        assert_eq!(names, ["GATE_A", "LCZ_ARMORY"]);
    }

    #[test]
    fn broadcast_arguments() {
        assert_eq!(broadcast_duration("5"), Some(5));
        assert_eq!(broadcast_duration("0"), None);
        assert_eq!(
            broadcast_flag("truncated", 3),
            Some(broadcast::flags::TRUNCATED)
        );
        assert_eq!(broadcast_flag("truncated", 2), None);
        assert_eq!(broadcast_flag("12", 5), None);
    }

    #[test]
    fn round_time_format() {
        assert_eq!(format_round_time(3725.5), "01:02:05.500");
    }

    #[test]
    fn pb1_roundtime_quantizes_before_reporting_and_preserves_ra_routing() {
        for elapsed in [None, Some(0.0), Some(0.0004)] {
            assert_eq!(
                round_time_response(elapsed),
                (false, "The round has not started yet!".to_owned())
            );
        }
        for (elapsed, expected) in [
            (0.0005, "00:00:00.001"),
            (59.9994, "00:00:59.999"),
            (59.9996, "00:01:00.000"),
            (86_399.999_6, "00:00:00.000"),
        ] {
            assert_eq!(
                round_time_response(Some(elapsed)),
                (true, format!("Round time: {expected}"))
            );
        }
        // Keep the existing, separate formatting for server stats.
        assert_eq!(format_round_time(59.9996), "00:00:59.999");

        let handlers = crate::admin::Handlers::new();
        for name in ["roundtime", "rtime", "rt"] {
            assert_eq!(handlers.remote_admin.get(name).unwrap().name, "roundtime");
            assert!(handlers.game_console.get(name).is_none());
            assert!(handlers.client.get(name).is_none());
        }
    }

    #[test]
    fn overcharge_zones_parse_like_the_enum() {
        assert_eq!(
            parse_zone("heavycontainment"),
            Some(zone::HEAVY_CONTAINMENT)
        );
        assert_eq!(parse_zone("Entrance"), Some(zone::ENTRANCE));
        assert_eq!(parse_zone("none"), Some(zone::NONE));
        assert_eq!(parse_zone("99"), Some(99));
        assert_eq!(parse_zone("surface2"), None);
        assert_eq!(zone_name(zone::LIGHT_CONTAINMENT), "LightContainment");
        assert_eq!(zone_name(99), "99");
    }

    #[test]
    fn intercom_state_words() {
        assert_eq!(parse_intercom_state("ENABLE"), Some(true));
        assert_eq!(parse_intercom_state("true"), Some(true));
        assert_eq!(parse_intercom_state("1"), Some(true));
        assert_eq!(parse_intercom_state("disabled"), Some(false));
        assert_eq!(parse_intercom_state("0"), Some(false));
        assert_eq!(parse_intercom_state("toggle"), None);
    }

    #[test]
    fn wave_names() {
        assert_eq!(parse_wave("mtf").map(|w| w.1), Some("NtfSpawnWave"));
        assert_eq!(
            parse_wave("ChaosMiniWave").map(|w| w.0),
            Some(Wave::ChaosMini)
        );
        assert!(parse_wave("nope").is_none());
    }

    #[test]
    fn wave_debug_floats_follow_the_runtime_general_format() {
        assert_eq!(csharp_float(330.0), "330");
        assert_eq!(csharp_float(0.65), "0.65");
        assert_eq!(csharp_float(-12.5), "-12.5");
        assert_eq!(csharp_float(1.0 / 3.0), "0.3333333");
        assert_eq!(csharp_float(12345678.0), "1.234568E+07");
        assert_eq!(csharp_float(0.0001234567), "0.0001234567");
        assert_eq!(csharp_float(f32::INFINITY), "Infinity");
        assert_eq!(csharp_float(f32::NAN), "NaN");
    }

    #[test]
    fn wave_flags_follow_enum_try_parse_combinations() {
        assert_eq!(WaveFlag::parse(" 0x8 "), Some(WaveFlag::Tokens));
        assert_eq!(WaveFlag::parse("Timer,Tokens"), Some(WaveFlag::Other(9)));
        assert_eq!(WaveFlag::parse(" Timer , Pause "), Some(WaveFlag::Other(3)));
        assert_eq!(WaveFlag::parse("Timer,All"), Some(WaveFlag::All));
        assert_eq!(WaveFlag::parse("256"), None);
    }

    #[test]
    fn wave_flags_follow_enum_try_parse() {
        assert_eq!(WaveFlag::parse("influence"), Some(WaveFlag::None));
        assert_eq!(WaveFlag::parse("tImEr"), Some(WaveFlag::Timer));
        assert_eq!(WaveFlag::parse("8"), Some(WaveFlag::Tokens));
        assert_eq!(WaveFlag::parse("16"), Some(WaveFlag::Spawn));
        assert_eq!(WaveFlag::parse("3"), Some(WaveFlag::Other(3)));
        assert_eq!(WaveFlag::parse("bogus"), None);
        assert!(!WaveFlag::Spawn.has_action());
        assert!(WaveFlag::Tokens.has_action());
    }
}
