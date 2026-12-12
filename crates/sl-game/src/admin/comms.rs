//! `RemoteAdmin.Communication`: the `$<id> <data>` requests of the admin panel and the
//! `$<id> ...` replies it parses.

use sl_admin::logs::{LogType, Module};
use sl_admin::permissions::perm;
use sl_net::ConnectionId;

use super::roles::{REAL_ID_PERMISSIONS, set_gameplay_data};
use super::targets;
use super::text::format_float;
use super::{Ctx, Sender};
use crate::roles::{role, role_name};
use crate::session::admin::{admin_flag, mute_flag};

/// `CommunicationProcessor.ServerCommunication` ids.
pub mod id {
    pub const PLAYER_LIST: i32 = 0;
    pub const PLAYER: i32 = 1;
    pub const PLAYER_QR: i32 = 2;
    pub const PLAYER_AUTH: i32 = 3;
    pub const GLOBAL_BAN: i32 = 5;
    pub const CLIPBOARD: i32 = 6;
    pub const SERVER_STATUS: i32 = 7;
    pub const TEAM_STATUS: i32 = 8;
    pub const DUMMY_ACTIONS: i32 = 9;
}

/// `RaClipboard.RaClipBoardType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clipboard {
    Ip = 0,
    UserId = 1,
    PlayerId = 2,
}

const OVERWATCH_BADGE: &str = "<link=RA_OverwatchEnabled><color=white>[</color><color=#03f8fc>\u{f06e}</color><color=white>]</color></link> ";
const MUTED_BADGE: &str =
    "<link=RA_Muted><color=white>[</color>\u{1f507}<color=white>]</color></link> ";
const ADMIN_BADGE: &str = "<link=RA_Admin><color=white>[\u{f406}]</color></link> ";
const DUMMY_BADGE: &str = "[<color=#fcba03>\u{1f4bb}</color>] ";
const COPY_ICON: &str = "\u{f0c5}";

/// `CommunicationProcessor`: a panel request by id. Unknown ids are ignored.
pub fn receive(ctx: &mut Ctx, sender: &Sender, id: i32, data: &str) {
    match id {
        id::PLAYER_LIST => player_list(ctx, sender, data),
        id::PLAYER => player_info(ctx, sender, data),
        id::PLAYER_AUTH => player_auth(ctx, sender, data),
        id::GLOBAL_BAN => global_ban(ctx, sender, data),
        id::SERVER_STATUS => server_status(ctx, sender),
        id::TEAM_STATUS => team_status(ctx, sender),
        id::DUMMY_ACTIONS => dummy_actions(ctx, sender),
        _ => {}
    }
}

/// `RaGlobalBan.ReceiveData`: the staff game client submits the ban over its own StaffAPI
/// session. The server responds to the encrypted request from the authenticated staff player.
fn global_ban(ctx: &mut Ctx, sender: &Sender, data: &str) {
    let Some((kind, target)) = data.split_once(' ') else {
        return;
    };
    let Ok(kind) = kind.parse::<i32>() else {
        return;
    };
    if target.is_empty() || !super::roles::may_globally_moderate(ctx, sender) {
        return;
    }
    let by_id = (kind == 1).then(|| target.parse::<i32>().ok()).flatten();
    let target = ctx.players.connections().into_iter().find(|&conn| {
        if kind == 1 {
            by_id.is_some() && ctx.player_id(conn) == by_id
        } else {
            ctx.player_nickname(conn).eq_ignore_ascii_case(target)
        }
    });
    let Some((conn, token)) = target.and_then(|conn| {
        ctx.auth
            .auth_token(conn)
            .map(|token| (conn, token.to_owned()))
    }) else {
        ctx.reply(sender, &format!("${} 0", id::GLOBAL_BAN), true, false, "");
        return;
    };
    ctx.server_log(
        Module::DataAccess,
        &format!(
            "{} accessed authentication token of {} for global moderation.",
            ctx.log_name(sender),
            ctx.logged_name(conn)
        ),
        LogType::RemoteAdminActivityMisc,
    );
    ctx.reply(
        sender,
        &format!("${} 1 {token}", id::GLOBAL_BAN),
        true,
        false,
        "",
    );
}

/// `RaDummyActions`: groups and action names for each networked dummy.
fn dummy_actions(ctx: &mut Ctx, sender: &Sender) {
    if ctx.players.dummies().is_empty() && matches!(sender, Sender::Player(_)) {
        return;
    }
    let mut data = format!("${} ${} ", id::DUMMY_ACTIONS, id::DUMMY_ACTIONS);
    for &conn in ctx.players.dummies() {
        let Some(handle) = ctx.players.get(conn) else {
            continue;
        };
        data.push_str(&format!("***{},", handle.net_id));
        // `RaDummyActions.AppendDummy` writes one word per catalogue entry: category
        // headers keep their `___` prefix; every word, including the last, is comma-terminated.
        for (group, action, category) in ctx.session.dummy_actions(conn) {
            if category {
                data.push_str(&format!("___{group},"));
            } else {
                data.push_str(&action);
                data.push(',');
            }
        }
    }
    ctx.reply(sender, &data, true, false, "");
}

/// `RaClipboard.Send`.
pub fn send_clipboard(ctx: &mut Ctx, sender: &Sender, kind: Clipboard, data: &str) {
    ctx.reply(
        sender,
        &format!("${} {} {data}", id::CLIPBOARD, kind as i32),
        true,
        false,
        "",
    );
}

/// `RaPlayerQR.Send`.
pub fn send_qr(ctx: &mut Ctx, sender: &Sender, big: bool, data: &str) {
    ctx.reply(
        sender,
        &format!("${} {} {data}", id::PLAYER_QR, u8::from(big)),
        true,
        false,
        "",
    );
}

/// `RaPlayerList.PlayerSorting`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sorting {
    Ids,
    Alphabetical,
    Class,
    Team,
}

/// `RaPlayerList.GetPrefix`: hidden badges hide the admin icon from those who may not see them.
fn prefix(ctx: &Ctx, conn: ConnectionId, view_local: bool, view_global: bool) -> &'static str {
    if ctx.players.is_dummy(conn) {
        return DUMMY_BADGE;
    }
    let Some(p) = ctx.roles.get(conn) else {
        return "";
    };
    if p.hidden_badge.as_deref().is_some_and(|b| !b.is_empty())
        && (!p.global_hidden || !view_local)
        && (p.global_hidden || !view_global)
    {
        return "";
    }
    if p.remote_admin { ADMIN_BADGE } else { "" }
}

/// `RaPlayerList.ReceiveData`: `<silent> <sorting> <descending>`.
fn player_list(ctx: &mut Ctx, sender: &Sender, data: &str) {
    let parts: Vec<&str> = data.split(' ').collect();
    let [silent, sorting, descending] = parts[..] else {
        return;
    };
    let (Ok(silent), Ok(sorting)) = (silent.parse::<i32>(), sorting.parse::<i32>()) else {
        return;
    };
    let sorting = match sorting {
        0 => Sorting::Ids,
        1 => Sorting::Alphabetical,
        2 => Sorting::Class,
        3 => Sorting::Team,
        _ => return,
    };
    let descending = descending == "1";
    let view_local = ctx.has_permission(sender, perm::VIEW_HIDDEN_BADGES);
    let view_global = ctx.has_permission(sender, perm::VIEW_HIDDEN_GLOBAL_BADGES);
    let mut order = ctx.target_connections();
    let id_of = |c: &ConnectionId| ctx.player_id(*c).unwrap_or(0);
    // OrderBy is a stable sort over AllHubs, which is in join order.
    match sorting {
        Sorting::Ids => order.sort_by_key(id_of),
        Sorting::Alphabetical => order.sort_by(|a, b| {
            ordinal_ignore_culture(&ctx.player_nickname(*a), &ctx.player_nickname(*b))
        }),
        Sorting::Class => order.sort_by_key(|c| (ctx.session.team_of(*c), role_of(ctx, *c))),
        Sorting::Team => order.sort_by_key(|c| ctx.session.team_of(*c)),
    }
    if descending {
        // OrderByDescending is stable too: equal keys keep their original order.
        match sorting {
            Sorting::Ids => order.sort_by_key(|c| std::cmp::Reverse(id_of(c))),
            Sorting::Alphabetical => order.sort_by(|a, b| {
                ordinal_ignore_culture(&ctx.player_nickname(*b), &ctx.player_nickname(*a))
            }),
            Sorting::Class => order
                .sort_by_key(|c| std::cmp::Reverse((ctx.session.team_of(*c), role_of(ctx, *c)))),
            Sorting::Team => order.sort_by_key(|c| std::cmp::Reverse(ctx.session.team_of(*c))),
        }
    }
    let mut out = String::from("\n");
    for conn in order {
        // Unverified players (not authenticated yet) are left out.
        if ctx.auth.user_id(conn).is_none() && ctx.auth.settings.online_mode {
            continue;
        }
        out.push_str(prefix(ctx, conn, view_local, view_global));
        if role_of(ctx, conn) == role::OVERWATCH {
            out.push_str(OVERWATCH_BADGE);
        }
        if ctx.session.is_muted(conn) {
            out.push_str(MUTED_BADGE);
        }
        out.push_str(&format!(
            "<color={{RA_ClassColor}}>({}) {}</color>",
            ctx.player_id(conn).unwrap_or(0),
            ctx.player_nickname(conn)
                .replace('\n', "")
                .replace("RA_", "")
        ));
        // StringBuilder.AppendLine uses Environment.NewLine.
        out.push_str(NEW_LINE);
    }
    ctx.reply(
        sender,
        &format!("${} {out}", id::PLAYER_LIST),
        true,
        silent != 1,
        "",
    );
}

/// `Environment.NewLine` of the official server, which runs on Windows or Linux; the panel
/// splits on `\n` and trims, so either works.
const NEW_LINE: &str = "\n";

/// `string.CompareTo` approximation for nicknames: case-insensitive first, then ordinal.
fn ordinal_ignore_culture(a: &str, b: &str) -> std::cmp::Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| a.cmp(b))
}

fn role_of(ctx: &Ctx, conn: ConnectionId) -> i8 {
    ctx.session.role(conn).map_or(role::NONE, |r| r.role)
}

/// `CommandProcessor.GetRoundedStat`: two decimals.
fn rounded(v: f32) -> String {
    format_float((v * 100.0).round() / 100.0)
}

/// `RaPlayer.ReceiveData`: `<sensitive?> <players>`; 0 asks for the IP address too.
fn player_info(ctx: &mut Ctx, sender: &Sender, data: &str) {
    let parts: Vec<&str> = data.split(' ').collect();
    if parts.len() != 2 {
        return;
    }
    let Ok(mode) = parts[0].parse::<i32>() else {
        return;
    };
    let redact_ip = mode == 1;
    let sensitive_perms = ctx.has_permission(sender, perm::PLAYER_SENSITIVE_DATA_ACCESS);
    let list = targets::process(ctx, &parts[1..], 0, false).players;
    if list.is_empty() {
        ctx.reply(sender, &format!("${} ", id::PLAYER), true, true, "");
        return;
    }
    let user_id_perms =
        sl_admin::PermissionsHandler::is_permitted(ctx.permissions(sender), REAL_ID_PERMISSIONS);
    if list.len() > 1 {
        if !redact_ip && !sensitive_perms {
            return;
        }
        let mut out = format!("${} ", id::PLAYER);
        out.push_str("<color=white>Multiple players selected:");
        out.push_str(&format!(
            "\nPlayer ID: <color=green><link=CP_ID>{COPY_ICON}</link></color>"
        ));
        out.push_str(&format!(
            "\nIP Address: {}",
            if redact_ip {
                "[REDACTED]".to_owned()
            } else {
                format!("<color=green><link=CP_IP>{COPY_ICON}</link></color>")
            }
        ));
        out.push_str(&format!(
            "\nUser ID: {}",
            if user_id_perms {
                format!("<color=green><link=CP_USERID>{COPY_ICON}</link></color>")
            } else {
                "[REDACTED]".to_owned()
            }
        ));
        out.push_str("</color>");
        let (mut ids, mut ips, mut users) = (String::new(), String::new(), String::new());
        let log_name = ctx.log_name(sender);
        for &conn in &list {
            ids.push_str(&format!("{}, ", ctx.player_id(conn).unwrap_or(0)));
            if !redact_ip {
                let text = format!(
                    "{log_name} accessed IP address of player {} ({}).",
                    ctx.player_id(conn).unwrap_or(0),
                    ctx.player_nickname(conn)
                );
                ctx.server_log(Module::DataAccess, &text, LogType::RemoteAdminActivityMisc);
                ips.push_str(ctx.auth.address(conn).unwrap_or_default());
                ips.push_str(", ");
            }
            if user_id_perms {
                users.push_str(ctx.auth.user_id(conn).unwrap_or_default());
                users.push_str(", ");
            }
        }
        send_clipboard(ctx, sender, Clipboard::PlayerId, &ids);
        send_clipboard(ctx, sender, Clipboard::Ip, &ips);
        send_clipboard(ctx, sender, Clipboard::UserId, &users);
        ctx.reply(sender, &out, true, true, "");
        return;
    }
    let target = list[0];
    if !redact_ip && !sensitive_perms {
        return;
    }
    let gameplay_data =
        sl_admin::PermissionsHandler::is_permitted(ctx.permissions(sender), perm::GAMEPLAY_DATA);
    if let Sender::Player(conn) = sender {
        set_gameplay_data(ctx, *conn, gameplay_data);
    }
    let player_id = ctx.player_id(target).unwrap_or(0);
    let nick = ctx.player_nickname(target);
    let mut out = format!("${} ", id::PLAYER);
    out.push_str(&format!("<color=white>Nickname: {nick}"));
    out.push_str(&format!(
        "\nPlayer ID: {player_id} <color=green><link=CP_ID>{COPY_ICON}</link></color>"
    ));
    let mut ip_clip = String::new();
    if redact_ip {
        out.push_str("\nIP Address: [REDACTED]");
    } else {
        let text = format!(
            "{} accessed IP address of player {player_id} ({nick}).",
            ctx.log_name(sender)
        );
        ctx.server_log(Module::DataAccess, &text, LogType::RemoteAdminActivityMisc);
        let address = ctx.auth.address(target).unwrap_or_default().to_owned();
        out.push_str(&format!("\nIP Address: {address} "));
        out.push_str(&format!(
            " <color=green><link=CP_IP>{COPY_ICON}</link></color>"
        ));
        ip_clip = address;
    }
    out.push_str("\nUser ID: ");
    let user_id = ctx.auth.user_id(target).unwrap_or_default().to_owned();
    let mut user_clip = String::new();
    if user_id_perms {
        if user_id.is_empty() {
            out.push_str("(none)");
        } else {
            out.push_str(&format!(
                "{user_id} <color=green><link=CP_USERID>{COPY_ICON}</link></color>"
            ));
        }
        user_clip = user_id.clone();
    } else {
        out.push_str("<color=#D4AF37>INSUFFICIENT PERMISSIONS</color>");
    }
    out.push_str("\nServer role: ");
    out.push_str(&ctx.roles.colored_role_string(target));
    // A player sender may always see hidden badges here (flag3/flag4 forced true).
    let (view_local, view_global) = match sender {
        Sender::Player(_) => (true, true),
        Sender::Console | Sender::Query(_) => (
            ctx.has_permission(sender, perm::VIEW_HIDDEN_BADGES),
            ctx.has_permission(sender, perm::VIEW_HIDDEN_GLOBAL_BADGES),
        ),
    };
    let target_roles = ctx.roles.get(target).cloned().unwrap_or_default();
    let has_hidden = target_roles
        .hidden_badge
        .as_deref()
        .is_some_and(|b| !b.is_empty());
    let can_see = !has_hidden
        || (target_roles.global_hidden && view_global)
        || (!target_roles.global_hidden && view_local);
    if can_see && has_hidden {
        out.push_str(&format!(
            "\n<color=#DC143C>Hidden role: </color>{}",
            target_roles.hidden_badge.as_deref().unwrap_or_default()
        ));
        out.push_str(&format!(
            "\n<color=#DC143C>Hidden role type: </color>{}",
            if target_roles.global_hidden {
                "GLOBAL"
            } else {
                "LOCAL"
            }
        ));
    }
    let mutes = ctx.session.mute_flags(target);
    if mutes != 0 {
        out.push_str("\nMUTE STATUS:");
        for (flag, name) in mute_flag::ALL {
            if mutes & flag == flag {
                out.push_str(" <color=#F70D1A>");
                out.push_str(name);
                out.push_str("</color>");
            }
        }
    }
    out.push_str("\nActive flag(s):");
    let flags = ctx.session.admin_flags(target);
    if flags & admin_flag::GOD_MODE != 0 {
        out.push_str(" <color=#659EC7>[GOD MODE]</color>");
    }
    if flags & admin_flag::NOCLIP != 0 {
        out.push_str(" <color=#DC143C>[NOCLIP ENABLED]</color>");
    } else if ctx.session.noclip_permitted(target) {
        out.push_str(" <color=#E52B50>[NOCLIP UNLOCKED]</color>");
    }
    if ctx.auth.do_not_track(target) {
        out.push_str(" <color=#BFFF00>[DO NOT TRACK]</color>");
    }
    if flags & admin_flag::BYPASS_MODE != 0 {
        out.push_str(" <color=#BFFF00>[BYPASS MODE]</color>");
    }
    if can_see && target_roles.remote_admin {
        out.push_str(" <color=#43C6DB>[RA AUTHENTICATED]</color>");
    }
    let target_role = role_of(ctx, target);
    if target_role == role::OVERWATCH {
        out.push_str(" <color=#008080>[OVERWATCH MODE]</color>");
    } else if gameplay_data {
        let health = ctx.session.health(target);
        out.push_str("\nClass: ");
        out.push_str(if target_role == role::NONE {
            "None"
        } else {
            role_name(target_role)
        });
        let (hp, ahp, hs) = health.map_or((0.0, 0.0, 0.0), |h| {
            (h.health, h.ahp.value(), h.hume_shield)
        });
        out.push_str(&format!(" <color=#fcff99>[HP: {}]</color>", rounded(hp)));
        out.push_str(&format!(" <color=green>[AHP: {}]</color>", rounded(ahp)));
        out.push_str(&format!(" <color=#977dff>[HS: {}]</color>", rounded(hs)));
        let p = ctx.session.role(target).map_or([0.0; 3], |r| r.position);
        out.push_str(&format!(
            "\nPosition: [{:.3}, {:.3}, {:.3}]",
            p[0], p[1], p[2]
        ));
    } else {
        out.push_str(
            "\n<color=#D4AF37>Some fields were hidden. GameplayData permission required.</color>",
        );
    }
    out.push_str("</color>");
    send_clipboard(ctx, sender, Clipboard::PlayerId, &player_id.to_string());
    send_clipboard(ctx, sender, Clipboard::Ip, &ip_clip);
    send_clipboard(ctx, sender, Clipboard::UserId, &user_clip);
    ctx.reply(sender, &out, true, true, "");
    let qr = if user_id_perms {
        user_id
    } else {
        String::new()
    };
    send_qr(ctx, sender, false, &qr);
}

/// `RaPlayerAuth.ReceiveData`: a player's signed authentication token as a QR code.
fn player_auth(ctx: &mut Ctx, sender: &Sender, data: &str) {
    if matches!(sender, Sender::Player(_))
        && ctx
            .check_permission(sender, perm::PLAYER_SENSITIVE_DATA_ACCESS)
            .is_err()
    {
        return;
    }
    let args: Vec<&str> = data.split(' ').collect();
    let list = targets::process(ctx, &args, 0, false).players;
    let [target] = list[..] else {
        return;
    };
    let Some(token) = ctx.auth.auth_token(target).map(str::to_owned) else {
        ctx.reply(
            sender,
            "PlayerInfo#Can't obtain auth token. Is server using offline mode or you selected the host?",
            false,
            true,
            "PlayerInfo",
        );
        return;
    };
    let text = format!(
        "{} accessed authentication token of player {} ({}).",
        ctx.log_name(sender),
        ctx.player_id(target).unwrap_or(0),
        ctx.player_nickname(target)
    );
    ctx.server_log(Module::DataAccess, &text, LogType::RemoteAdminActivityMisc);
    let logged = ctx.logged_name(target);
    ctx.reply(
        sender,
        &format!(
            "PlayerInfo#<color=white>Displayed Authentication token of player {logged}</color>"
        ),
        true,
        true,
        "null",
    );
    send_qr(ctx, sender, true, &token);
}

/// `RaClientDataRequest.ReceiveData`: the reply repeats `$<id> ` because the builder already
/// starts with it.
fn client_data(ctx: &mut Ctx, sender: &Sender, id: i32, data: &str) {
    ctx.reply(sender, &format!("${id} ${id} {data}"), true, false, "");
}

/// `RaServerStatus`: round lock, lobby lock, warhead lock, friendly fire, spawn protection.
fn server_status(ctx: &mut Ctx, sender: &Sender) {
    let flags = [
        ctx.session.round_locked(),
        ctx.session.round.lobby_lock,
        ctx.session.warhead().is_some_and(|w| w.locked),
        ctx.session.config.friendly_fire,
        // SpawnProtected.IsProtectionEnabled (spawn_protect_enabled).
        ctx.session.config.spawn_protect.enabled,
    ];
    let data: String = flags.iter().map(|f| format!("{},", u8::from(*f))).collect();
    client_data(ctx, sender, id::SERVER_STATUS, &data);
}

/// `RaTeamStatus`: per wave its tokens, influence, next threshold, time left and pause flag.
fn team_status(ctx: &mut Ctx, sender: &Sender) {
    let mut data = String::new();
    for w in ctx.session.wave_status() {
        data.push_str(&format!(
            "{},{},{},{},{};",
            w.tokens,
            format_float(w.influence),
            format_float(w.threshold),
            format_float(w.time_left),
            u8::from(w.paused)
        ));
    }
    client_data(ctx, sender, id::TEAM_STATUS, &data);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounding_keeps_two_decimals() {
        assert_eq!(rounded(99.996), "100");
        assert_eq!(rounded(12.345), "12.35");
        assert_eq!(rounded(0.0), "0");
    }
}
