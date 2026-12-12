//! Player administration: bans and kicks (`BanCommand`, `OfflineBanCommand`, `UnbanCommand`,
//! `BanPlayer`), voice mutes (`CommandSystem.Commands.RemoteAdmin.MutingAndIntercom`) and
//! groups (`SetGroupCommand`, `PermissionsManagementCommand`).
//!
//! `ExternalLookupCommand` (Central Server player lookup) is not ported.

use std::net::IpAddr;

use sl_admin::bans::{relative_time_to_seconds, required_ban_permission, validate_nick};
use sl_admin::logs::{LogType, Module};
use sl_admin::permissions::perm;
use sl_admin::{BanDetails, BanType, PermissionsError};
use sl_net::ConnectionId;

use super::shared::groups;
use super::{Entry, affected};
use crate::admin::command::{CommandDef, Outcome, Registry};
use crate::admin::{Ctx, Sender, broadcast, roles, targets};
use crate::session::admin::mute_flag;

pub fn commands() -> Vec<Entry> {
    vec![
        Entry::new(
            "BanCommand",
            CommandDef::new("ban", "Bans a player.", ban)
                .usage(&["%player%", "Duration", "Reason"]),
        ),
        Entry::new(
            "GbanKickCommand",
            CommandDef::new(
                "gban-kick",
                "Internal global banning use only.",
                global_ban_kick,
            )
            .hidden(),
        ),
        Entry::new(
            "OfflineBanCommand",
            CommandDef::new(
                "offlineban",
                "Offline bans a specified Authid/IP Address.",
                offline_ban,
            )
            .aliases(&["oban"])
            .usage(&["AuthId/IP Address", "Duration", "Reason"]),
        ),
        Entry::new(
            "UnbanCommand",
            CommandDef::new("unban", "Unbans the specified AuthID or IP Address.", unban)
                .aliases(&["pardon"])
                .usage(&["id/ip", "AuthID/IP Address"]),
        ),
        Entry::new(
            "MuteCommand",
            CommandDef::new(
                "mute",
                "Prevents the specified player(s) from being able to speak.",
                mute,
            )
            .usage(&["%player%"]),
        ),
        Entry::new(
            "UnmuteCommand",
            CommandDef::new(
                "unmute",
                "Allows the specified player(s) to speak again.",
                unmute,
            )
            .usage(&["%player%"]),
        ),
        Entry::new(
            "IntercomMuteCommand",
            CommandDef::new(
                "imute",
                "Prevents the specified player(s) from being able to speak over the intercom.",
                intercom_mute,
            )
            .usage(&["%player%"]),
        ),
        Entry::new(
            "IntercomUnmuteCommand",
            CommandDef::new(
                "iunmute",
                "Allows the specified player(s) from being able to speak over the intercom again.",
                intercom_unmute,
            )
            .usage(&["%player%"]),
        ),
        Entry::new(
            "SetGroupCommand",
            CommandDef::new(
                "setgroup",
                "Temporarily assigns the specified player(s) to a specified group.",
                set_group,
            )
            .aliases(&["sg", "setrole"])
            .usage(&["%player%", "Group (-1 Removes)"]),
        ),
        Entry::new(
            "PermissionsManagementCommand",
            CommandDef::new(
                "permissionsmanagement",
                "Permissions management system. Type \"pm\" for help.",
                permissions_management,
            )
            .aliases(&["pm"])
            .subcommands(pm_subcommands),
        ),
    ]
}

/// "To execute this command provide at least N argument(s)!" with the usage line.
fn not_enough(command: &CommandDef, count: usize) -> Outcome {
    let plural = if count == 1 { "argument" } else { "arguments" };
    (
        false,
        format!(
            "To execute this command provide at least {count} {plural}!\nUsage: {} {}",
            command.name,
            command.display_usage()
        ),
    )
}

fn def_of(name: &str) -> CommandDef {
    commands()
        .into_iter()
        .map(|e| e.def)
        .chain(pm_subcommands().all().iter().copied())
        .chain(group_subcommands().all().iter().copied())
        .find(|c| c.name == name)
        .expect("command defined in this module")
}

fn log(ctx: &mut Ctx, module: Module, text: &str, kind: LogType) {
    ctx.server_log(module, text, kind);
}

/// `BanPlayer.KickUser`.
fn kick_user(ctx: &mut Ctx, target: ConnectionId, reason: &str) {
    ctx.auth.kick(
        ctx.players,
        ctx.world,
        ctx.server,
        target,
        &format!("You have been kicked. Reason: {reason}"),
        ctx.now,
    );
}

/// `GbanKickCommand` and `BanPlayer.GlobalBanUser`.
fn global_ban_kick(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if sender.conn().is_none() {
        return (
            false,
            "This command can only be executed by players in-game.".to_owned(),
        );
    }
    if !roles::may_globally_moderate(ctx, sender) {
        return (
            false,
            "You do not have permission to run this command. Did you mean \"ban\"?".to_owned(),
        );
    }
    let [id, encoded_message] = args else {
        return (
            false,
            "To run this program, type exactly 2 argument!.".to_owned(),
        );
    };
    let targets = targets::process(ctx, &[*id], 0, false).players;
    let [target] = targets[..] else {
        return (false, "This command only accepts one player ID.".to_owned());
    };
    let Some(message) = sl_auth::token::base64_utf8(encoded_message) else {
        return (false, "Invalid global ban message.".to_owned());
    };
    let settings = &ctx.info.bans;
    if settings.gban_ban_ip
        && settings.ip_banning
        && let Some(ip) = ctx
            .auth
            .address(target)
            .filter(|ip| ip.parse::<IpAddr>().is_ok())
    {
        let name = validate_nick(
            &ctx.player_nickname(target),
            settings.nickname_max_length,
            settings.nickname_trim_unicode,
        );
        let ban = BanDetails::new(
            &name,
            ip,
            i64::from(u32::MAX),
            "You have been Globally Banned.",
            &ctx.log_name(sender),
            ctx.utc,
        );
        if let Err(error) = ctx.data.bans.issue_ban(ban, BanType::Ip) {
            ctx.log(format!(
                "Failed to write the global moderation IP ban: {error}"
            ));
        }
    }
    ctx.auth.kick(
        ctx.players,
        ctx.world,
        ctx.server,
        target,
        &message,
        ctx.now,
    );
    ctx.server_log(
        Module::Administrative,
        &format!(
            "{} globally banned and kicked {}.",
            ctx.log_name(sender),
            ctx.logged_name(target)
        ),
        LogType::RemoteAdminActivityGameChanging,
    );
    (true, format!("Done! Globally banned and kicked {id}."))
}

/// `BanPlayer.BanUser` for a connected player: a kick for 0 seconds; otherwise an IP ban
/// (`ApplyIpBan`, with `ip_banning`), a user id ban, and the disconnect. Global staff
/// (`BypassStaff`) is not ported, so nobody is exempt.
fn ban_user(ctx: &mut Ctx, sender: &Sender, target: ConnectionId, reason: &str, duration: i64) {
    if duration == 0 {
        kick_user(ctx, target, reason);
        return;
    }
    let settings = &ctx.info.bans;
    let name = validate_nick(
        &ctx.player_nickname(target),
        settings.nickname_max_length,
        settings.nickname_trim_unicode,
    );
    let issuer = ctx.log_name(sender);
    let ip = ctx.auth.address(target).unwrap_or_default().to_owned();
    if settings.ip_banning && !ip.is_empty() {
        let ban = BanDetails::new(&name, &ip, duration, reason, &issuer, ctx.utc);
        if let Err(e) = ctx.data.bans.issue_ban(ban, BanType::Ip) {
            ctx.log(format!("Failed to write the IP ban: {e}"));
        }
    }
    if let Some(user_id) = ctx.auth.user_id(target).map(str::to_owned) {
        let ban = BanDetails::new(&name, &user_id, duration, reason, &issuer, ctx.utc);
        if let Err(e) = ctx.data.bans.issue_ban(ban, BanType::UserId) {
            ctx.log(format!("Failed to write the user id ban: {e}"));
        }
    }
    ctx.auth.kick(
        ctx.players,
        ctx.world,
        ctx.server,
        target,
        &format!("You have been banned. Reason: {reason}"),
        ctx.now,
    );
}

/// `BanCommand`: bans (or, for duration 0, kicks) the targets. Kicking needs any banning
/// permission; longer bans need the permission for their length.
fn ban(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if args.len() < 3 {
        let def = def_of("ban");
        return (
            false,
            format!(
                "To execute this command provide at least 2 arguments!\nUsage: ban {}",
                def.display_usage()
            ),
        );
    }
    let t = targets::process(ctx, args, 0, false);
    let Some(mut rest) = t.rest else {
        return (
            false,
            format!(
                "An error occured while processing this command.\nUsage: {}",
                def_of("ban").display_usage()
            ),
        );
    };
    let Some(duration_text) = rest.first().cloned() else {
        return (false, "Invalid time: ".to_owned());
    };
    let reason = rest[1..].join(" ");
    let Some(mut duration) = relative_time_to_seconds(&duration_text, 60) else {
        return (false, format!("Invalid time: {duration_text}"));
    };
    if duration < 0 {
        duration = 0;
        rest[0] = "0".to_owned();
    }
    let required = required_ban_permission(duration);
    let check = if duration == 0 {
        ctx.check_any_permission(
            sender,
            &[
                perm::KICKING_AND_SHORT_TERM_BANNING,
                perm::BANNING_UP_TO_DAY,
                perm::LONG_TERM_BANNING,
            ],
        )
    } else {
        ctx.check_permission(sender, required)
    };
    if let Err(e) = check {
        return (false, e);
    }
    let shown_duration = rest[0].clone();
    let mut done = 0u16;
    let mut failures = 0u16;
    let mut last_error = String::new();
    for target in t.players {
        let combined = ctx.player_nickname(target);
        if !sender.full_permissions() {
            let required = ctx
                .roles
                .get(target)
                .and_then(|p| p.group.as_ref())
                .map_or(0, |g| g.required_kick_power);
            let power = ctx.kick_power(sender);
            if required > power {
                failures += 1;
                last_error = format!(
                    "You can't kick/ban {combined}. Required kick power: {required}, your kick power: {power}."
                );
                ctx.reply(sender, &last_error, false, true, "");
                continue;
            }
        }
        let text = format!(
            "{} banned player {}. Ban duration: {shown_duration}. Reason: {}.",
            ctx.log_name(sender),
            ctx.logged_name(target),
            if reason.is_empty() { "(none)" } else { &reason }
        );
        log(
            ctx,
            Module::Administrative,
            &text,
            LogType::RemoteAdminActivityGameChanging,
        );
        let settings = ctx.info.bans.clone();
        if duration == 0 && settings.broadcast_kicks {
            let text = settings.broadcast_kick_text.replace("%nick%", &combined);
            broadcast::rpc_add_element(
                ctx,
                &text,
                settings.broadcast_kick_duration,
                broadcast::flags::NORMAL,
            );
        } else if duration != 0 && settings.broadcast_bans {
            let text = settings.broadcast_ban_text.replace("%nick%", &combined);
            broadcast::rpc_add_element(
                ctx,
                &text,
                settings.broadcast_ban_duration,
                broadcast::flags::NORMAL,
            );
        }
        ban_user(ctx, sender, target, &reason, duration);
        done += 1;
    }
    if failures == 0 {
        let verb = match shown_duration.parse::<i32>() {
            Ok(n) if n <= 0 => "Kicked",
            _ => "Banned",
        };
        let s = if done == 1 { "!" } else { "s!" };
        return (true, format!("Done! {verb} {done} player{s}"));
    }
    (
        false,
        format!(
            "Failed to execute the command! Failures: {failures}\nLast error log:\n{last_error}"
        ),
    )
}

/// `Misc.ValidateIpOrHostname(.., allowHostname: false, allowLocalhost: false)`.
fn is_remote_ip(text: &str) -> bool {
    text.parse::<IpAddr>().is_ok_and(|ip| !ip.is_loopback())
}

/// `OfflineBanCommand`: a user id (with `@`) or an IP address that need not be online.
fn offline_ban(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if args.len() < 3 {
        return (
            false,
            format!(
                "To execute this command provide at least 3 arguments!\nUsage: oban {}",
                def_of("offlineban").display_usage()
            ),
        );
    }
    let reason = args[2..].join(" ");
    let Some(duration) = relative_time_to_seconds(args[1], 60) else {
        return (false, format!("Invalid time: {}", args[1]));
    };
    let duration = duration.max(0);
    let check = if duration == 0 {
        ctx.check_any_permission(
            sender,
            &[
                perm::KICKING_AND_SHORT_TERM_BANNING,
                perm::BANNING_UP_TO_DAY,
                perm::LONG_TERM_BANNING,
            ],
        )
    } else {
        ctx.check_permission(sender, required_ban_permission(duration))
    };
    if let Err(e) = check {
        return (false, e);
    }
    let id = args[0];
    let ip = is_remote_ip(id);
    if !ip && !id.contains('@') {
        return (
            false,
            "Target must be a valid UserID or IP (v4 or v6) address.".to_owned(),
        );
    }
    let kind = if ip { "IP address" } else { "UserID" };
    let text = format!(
        "{} banned an offline player with {kind} {id}. Ban duration: {}. Reason: {}.",
        ctx.log_name(sender),
        args[1],
        if reason.is_empty() { "(none)" } else { &reason }
    );
    log(
        ctx,
        Module::Administrative,
        &text,
        LogType::RemoteAdminActivityGameChanging,
    );
    let ban = BanDetails::new(
        "Unknown - offline ban",
        id,
        duration,
        &reason,
        &ctx.log_name(sender),
        ctx.utc,
    );
    let ban_type = if ip { BanType::Ip } else { BanType::UserId };
    if let Err(e) = ctx.data.bans.issue_ban(ban, ban_type) {
        return (false, format!("Failed to write the ban: {e}"));
    }
    (
        true,
        format!("{kind} {id} has been banned from this server."),
    )
}

/// `UnbanCommand`.
fn unban(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::LONG_TERM_BANNING) {
        return (false, e);
    }
    if args.len() < 2 {
        return not_enough(&def_of("unban"), 2);
    }
    let (ban_type, text) = match args[0] {
        "id" | "playerid" | "player" => (
            BanType::UserId,
            format!(
                "{} unbanned player with id {}.",
                ctx.log_name(sender),
                args[1]
            ),
        ),
        "ip" | "address" => (
            BanType::Ip,
            format!("{} unbanned IP address {}.", ctx.log_name(sender), args[1]),
        ),
        // `$"...{Usage}"` prints the array's type name.
        _ => {
            return (
                false,
                "Incorrect syntax! Usage: unbanSystem.String[]".to_owned(),
            );
        }
    };
    log(
        ctx,
        Module::Administrative,
        &text,
        LogType::RemoteAdminActivityGameChanging,
    );
    if let Err(e) = ctx.data.bans.remove_ban(args[1], ban_type) {
        return (false, format!("Failed to remove the ban: {e}"));
    }
    (true, "Done!".to_owned())
}

/// `VoiceChatMutes.IssueLocalMute` / `RevokeLocalMute`: the mutes file, then the flags of the
/// player online with that user id.
fn set_local_mute(ctx: &mut Ctx, user_id: &str, intercom: bool, muted: bool) {
    let changed = if muted {
        ctx.data.mutes.issue_local_mute(user_id, intercom)
    } else {
        ctx.data.mutes.revoke_local_mute(user_id, intercom)
    };
    let changed = match changed {
        Ok(changed) => changed,
        Err(e) => {
            ctx.log(format!("Failed to write mutes.txt: {e}"));
            return;
        }
    };
    if !changed {
        return;
    }
    let flag = if intercom {
        mute_flag::LOCAL_INTERCOM
    } else {
        mute_flag::LOCAL_REGULAR
    };
    let online = ctx
        .join_order
        .iter()
        .copied()
        .find(|c| ctx.auth.user_id(*c) == Some(user_id));
    if let Some(conn) = online {
        let old = ctx.session.mute_flags(conn);
        let new = if muted { old | flag } else { old & !flag };
        ctx.session.set_mute_flags(conn, new, ctx.server, ctx.now);
    }
}

/// The four mute commands: `BanningUpToDay`, `LongTermBanning` or `PlayersManagement`.
fn mute_targets(
    name: &str,
    args: &[&str],
    sender: &Sender,
    ctx: &mut Ctx,
    intercom: bool,
    muted: bool,
    verb: &str,
) -> Outcome {
    if let Err(e) = ctx.check_any_permission(
        sender,
        &[
            perm::BANNING_UP_TO_DAY,
            perm::LONG_TERM_BANNING,
            perm::PLAYERS_MANAGEMENT,
        ],
    ) {
        return (false, e);
    }
    if args.is_empty() {
        return not_enough(&def_of(name), 1);
    }
    let t = targets::process(ctx, args, 0, false);
    let mut count = 0;
    for target in t.players {
        let user_id = ctx.auth.user_id(target).unwrap_or_default().to_owned();
        set_local_mute(ctx, &user_id, intercom, muted);
        let text = format!(
            "{} {verb} {}.",
            ctx.log_name(sender),
            ctx.logged_name(target)
        );
        log(
            ctx,
            Module::Administrative,
            &text,
            LogType::RemoteAdminActivityGameChanging,
        );
        count += 1;
    }
    (true, affected(count))
}

/// `MuteCommand`.
fn mute(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    mute_targets("mute", args, sender, ctx, false, true, "muted player")
}

/// `UnmuteCommand`.
fn unmute(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    mute_targets("unmute", args, sender, ctx, false, false, "unmuted player")
}

/// `IntercomMuteCommand`.
fn intercom_mute(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    mute_targets(
        "imute",
        args,
        sender,
        ctx,
        true,
        true,
        "issued an intercom mute to player",
    )
}

/// `IntercomUnmuteCommand`.
fn intercom_unmute(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    mute_targets(
        "iunmute",
        args,
        sender,
        ctx,
        true,
        false,
        "revoked an intercom mute of player",
    )
}

/// `SetGroupCommand`: the group until the player leaves (the config is not changed).
fn set_group(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SET_GROUP) {
        return (false, e);
    }
    if args.len() < 2 {
        return not_enough(&def_of("setgroup"), 2);
    }
    let t = targets::process(ctx, args, 0, false);
    let name = t
        .rest
        .as_ref()
        .and_then(|r| r.first())
        .cloned()
        .unwrap_or_default();
    let group = if name == "-1" {
        None
    } else {
        match ctx.data.permissions.group(&name) {
            Some(g) => Some(g.clone()),
            None => {
                return (
                    false,
                    "Requested group doesn't exist! Use group \"-1\" to remove user group."
                        .to_owned(),
                );
            }
        }
    };
    let mut done = 0;
    let mut failures = 0;
    let mut errors = String::new();
    for target in t.players {
        if !ctx.auth.has_encryption_key(target) {
            errors.push_str(&format!(
                "Empty encryption key of player {}. Make sure to use online mode or ask that player to use RA password before changing the role.\n",
                ctx.player_nickname(target)
            ));
            failures += 1;
            continue;
        }
        let text = match group {
            None => format!(
                "{} removed local group from player {}.",
                ctx.log_name(sender),
                ctx.logged_name(target)
            ),
            Some(_) => format!(
                "{} set local group of player {} to {name}.",
                ctx.log_name(sender),
                ctx.logged_name(target)
            ),
        };
        log(
            ctx,
            Module::Permissions,
            &text,
            LogType::RemoteAdminActivityGameChanging,
        );
        roles::set_group(ctx, target, group.clone(), true, false);
        done += 1;
    }
    if failures == 0 {
        return (true, affected(done));
    }
    (
        false,
        format!("Failed to execute the command! Failures: {failures}\nError log:\n{errors}"),
    )
}

fn pm_subcommands() -> Registry {
    Registry::of([
        CommandDef::new("groups", "Lists all defined server groups.", groups),
        CommandDef::new("reload", "Reloads the permissions file.", pm_reload).aliases(&["rl"]),
        CommandDef::new(
            "setgroup",
            "Sets a player's group. (Use \"-1\" as the group name to remove a group.)",
            pm_set_group,
        )
        .usage(&["UserId", "Group (-1 to remove)"]),
        CommandDef::new(
            "users",
            "List all the users that are assigned to any group.",
            pm_users,
        ),
        CommandDef::new("group", "Group management", pm_group)
            .aliases(&["gr"])
            .subcommands(group_subcommands),
    ])
}

const PM_HELP: &str = "Permissions manager help:\nSyntax: pm action\n\nAvailable actions:\ngroups - lists all groups\ngroup info <group name> - prints group info\ngroup grant <group name> <permission name> - grants permission to a group\ngroup revoke <group name> <permission name> - revokes permission from a group\ngroup setcolor <group name> <color name> - sets group color\ngroup settag <group name> <tag> - sets group tag\ngroup enablecover <group name> - enables badge cover for group\ngroup disablecover <group name> - disables badge cover for group\n\nusers - lists all privileged users\nsetgroup <UserID> <group name> - sets membership of user (use group name \"-1\" to remove user from group)\nreload - reloads permission file\n\n\"< >\" are only used to indicate the arguments, don't put them\nMore commands will be added in the next versions of the game";

/// `PermissionsManagementCommand`.
fn permissions_management(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    pm_subcommands().execute_parent(args, sender, ctx, |args, _, _| {
        if args.is_empty() {
            (true, PM_HELP.to_owned())
        } else {
            (
                true,
                "Unknown subcommand. Type \"pm\" for a list of valid subcommands.".to_owned(),
            )
        }
    })
}

fn misc_log(ctx: &mut Ctx, text: &str) {
    log(
        ctx,
        Module::Administrative,
        text,
        LogType::RemoteAdminActivityMisc,
    );
}

/// `PermissionsManagement.ReloadCommand`.
fn pm_reload(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PERMISSIONS_MANAGEMENT) {
        return (false, e);
    }
    let text = format!("{} reloaded permissions files.", ctx.log_name(sender));
    misc_log(ctx, &text);
    if let Err(e) = ctx.data.permissions.reload() {
        return (false, e.to_string());
    }
    (true, "Permissions file reloaded.".to_owned())
}

/// `PermissionsManagement.SetGroupCommand`: membership in `config_remoteadmin.txt`.
fn pm_set_group(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PERMISSIONS_MANAGEMENT) {
        return (false, e);
    }
    if args.len() < 2 {
        return not_enough(&def_of("setgroup"), 2);
    }
    let group = (args[1] != "-1").then_some(args[1]);
    if let Some(g) = group
        && ctx.data.permissions.group(g).is_none()
    {
        return (false, "Group can't be found.".to_owned());
    }
    let text = format!(
        "{} set server group of {} to {}.",
        ctx.log_name(sender),
        args[0],
        group.unwrap_or_default()
    );
    misc_log(ctx, &text);
    if let Err(e) = ctx.data.permissions.set_member(args[0], group) {
        return (false, e.to_string());
    }
    (
        true,
        "User permissions updated. If user is online, please use \"setgroup\" command to change it now (without this command, new role will be applied during next round).".to_owned(),
    )
}

/// `PermissionsManagement.UsersCommand`.
fn pm_users(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PERMISSIONS_MANAGEMENT) {
        return (false, e);
    }
    let mut out = "Players with assigned groups:".to_owned();
    for (user, group) in ctx
        .data
        .permissions
        .config()
        .get_string_dictionary("Members")
    {
        out.push_str(&format!("\n{user} - {group}"));
    }
    (true, out)
}

fn group_subcommands() -> Registry {
    Registry::of([
        CommandDef::new(
            "disablecover",
            "Disables badge cover for a group.",
            group_disable_cover,
        )
        .usage(&["Group Name"]),
        CommandDef::new(
            "enablecover",
            "Enables badge cover for a group.",
            group_enable_cover,
        )
        .usage(&["Group Name"]),
        CommandDef::new("grant", "Grants a permission to a group.", group_grant)
            .usage(&["Group Name", "Permission Name"]),
        CommandDef::new("info", "Displays group info.", group_info).usage(&["Group Name"]),
        CommandDef::new(
            "revoke",
            "Revokes a permission group from a group.",
            group_revoke,
        )
        .usage(&["Group Name", "Permission Name"]),
        CommandDef::new(
            "setcolor",
            "Sets the badge color for a group.",
            group_set_color,
        )
        .usage(&["Group Name", "Color"]),
        CommandDef::new("settag", "Sets the badge text for a group.", group_set_tag)
            .usage(&["Group Name", "Tag"]),
    ])
}

/// `GroupCommand`.
fn pm_group(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    group_subcommands().execute_parent(args, sender, ctx, |_, _, _| {
        (
            true,
            "Invalid subcommand. Available commands: info, grant, setcolor, settag, enablecover."
                .to_owned(),
        )
    })
}

/// The permission and argument checks every `pm group` subcommand starts with.
fn group_command<'a>(
    name: &str,
    count: usize,
    args: &[&'a str],
    sender: &Sender,
    ctx: &Ctx,
) -> Result<&'a str, Outcome> {
    ctx.check_permission(sender, perm::PERMISSIONS_MANAGEMENT)
        .map_err(|e| (false, e))?;
    if args.len() < count {
        return Err(not_enough(&def_of(name), count));
    }
    if ctx.data.permissions.group(args[0]).is_none() {
        return Err((false, "Group can't be found.".to_owned()));
    }
    Ok(args[0])
}

fn written(result: Result<(), PermissionsError>, response: String) -> Outcome {
    match result {
        Ok(()) => (true, response),
        Err(e) => (false, e.to_string()),
    }
}

fn group_cover(args: &[&str], sender: &Sender, ctx: &mut Ctx, enable: bool) -> Outcome {
    let name = if enable {
        "enablecover"
    } else {
        "disablecover"
    };
    let group = match group_command(name, 1, args, sender, ctx) {
        Ok(g) => g,
        Err(o) => return o,
    };
    let verb = if enable { "Enabled" } else { "Disabled" };
    let text = format!(
        "{} {} cover for group {group}.",
        ctx.log_name(sender),
        verb.to_lowercase()
    );
    misc_log(ctx, &text);
    let result = ctx.data.permissions.set_cover(group, enable);
    written(result, format!("{verb} cover for group {group}."))
}

/// `Group.DisableCoverCommand`.
fn group_disable_cover(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    group_cover(args, sender, ctx, false)
}

/// `Group.EnableCoverCommand`.
fn group_enable_cover(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    group_cover(args, sender, ctx, true)
}

fn group_permission(args: &[&str], sender: &Sender, ctx: &mut Ctx, grant: bool) -> Outcome {
    let name = if grant { "grant" } else { "revoke" };
    let group = match group_command(name, 2, args, sender, ctx) {
        Ok(g) => g,
        Err(o) => return o,
    };
    let permission = args[1];
    let result = if grant {
        ctx.data.permissions.grant_permission(group, permission)
    } else {
        ctx.data.permissions.revoke_permission(group, permission)
    };
    if result.is_ok() {
        let verb = if grant { "granted" } else { "revoked" };
        let text = format!(
            "{} {verb} permission {permission} to group {group}.",
            ctx.log_name(sender)
        );
        misc_log(ctx, &text);
    }
    written(result, "Permissions updated.".to_owned())
}

/// `Group.GrantCommand`.
fn group_grant(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    group_permission(args, sender, ctx, true)
}

/// `Group.RevokeCommand`.
fn group_revoke(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    group_permission(args, sender, ctx, false)
}

/// `Group.InfoCommand`.
fn group_info(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = group_command("info", 1, args, sender, ctx) {
        return e;
    }
    let Some(g) = ctx.data.permissions.group(args[0]) else {
        return (false, "Group can't be found.".to_owned());
    };
    let yes = |b: bool| if b { "YES" } else { "NO" };
    (
        true,
        format!(
            "Details of group {}\nTag text: {}\nTag color: {}\nPermissions: {}\nCover: {}\nHidden by default: {}\nKick power: {}\nRequired kick power: {}",
            args[0],
            g.badge_text,
            g.badge_color,
            g.permissions,
            yes(g.cover),
            yes(g.hidden_by_default),
            g.kick_power,
            g.required_kick_power
        ),
    )
}

/// `Group.SetColorCommand`: a named colour that is not reserved for global badges.
fn group_set_color(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    let group = match group_command("setcolor", 2, args, sender, ctx) {
        Ok(g) => g,
        Err(o) => return o,
    };
    let color = args[1];
    match ctx.roles.named_color(color) {
        None => {
            return (
                false,
                "The entered color was invalid! Type \"colors\" for a list of available colors."
                    .to_owned(),
            );
        }
        Some(c) if c.restricted => {
            return (
                false,
                "The color you have chosen is restricted to global badges only.".to_owned(),
            );
        }
        Some(_) => {}
    }
    let text = format!(
        "{} set color of group {group} to {color}.",
        ctx.log_name(sender)
    );
    misc_log(ctx, &text);
    let result = ctx.data.permissions.set_badge_color(group, color);
    written(result, format!("Group color updated to: {color}"))
}

/// `Group.SetTagCommand`: the second argument only (no log line in the C# either).
fn group_set_tag(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    let group = match group_command("settag", 2, args, sender, ctx) {
        Ok(g) => g,
        Err(o) => return o,
    };
    let result = ctx.data.permissions.set_badge_text(group, args[1]);
    written(result, "Group tag updated.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_ban_targets() {
        assert!(is_remote_ip("192.168.1.5"));
        assert!(is_remote_ip("2001:db8::1"));
        assert!(!is_remote_ip("127.0.0.1"));
        assert!(!is_remote_ip("76561198000000000@steam"));
    }

    #[test]
    fn affected_counts() {
        assert_eq!(affected(1), "Done! The request affected 1 player!");
        assert_eq!(affected(2), "Done! The request affected 2 players!");
    }

    #[test]
    fn usage_lines() {
        let (ok, text) = not_enough(&def_of("unban"), 2);
        assert!(!ok);
        assert_eq!(
            text,
            "To execute this command provide at least 2 arguments!\nUsage: unban [id/ip] [AuthID/IP Address] "
        );
        assert!(pm_subcommands().get("gr").is_some());
        assert!(group_subcommands().get("settag").is_some());
    }
}
