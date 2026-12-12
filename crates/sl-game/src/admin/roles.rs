//! `ServerRoles`: a player's local group, badge and Remote Admin access.
//!
//! Global badges and staff flags come from the authenticated badge token. The server's
//! permissions settings decide which flags grant access.

use std::collections::HashMap;
use std::path::Path;

use mirror_proto::{NetworkReader, NetworkWriter, RemoteCall, function_hash};
use serde::Deserialize;
use serde_json::json;
use sl_admin::UserGroup;
use sl_admin::logs::{LogType, Module};
use sl_admin::permissions::perm;
use sl_net::ConnectionId;
use sl_net::server::RELIABLE;

use super::{Ctx, Sender};

const SERVER_ROLES: &str = "ServerRoles";
const QUERY_PROCESSOR: &str = "RemoteAdmin.QueryProcessor";
const TARGET_SET_REMOTE_ADMIN: &str =
    "System.Void ServerRoles::TargetSetRemoteAdmin(System.Boolean)";
const TARGET_SET_HIDDEN_ROLE: &str =
    "System.Void ServerRoles::TargetSetHiddenRole(Mirror.NetworkConnection,System.String)";
const RPC_RESET_FIXED: &str = "System.Void ServerRoles::RpcResetFixed()";
pub const CMD_SET_LOCAL_TAG_PREFERENCES: &str = "System.Void ServerRoles::CmdSetLocalTagPreferences(ServerRoles/BadgePreferences,ServerRoles/BadgeVisibilityPreferences,ServerRoles/BadgeVisibilityPreferences,System.Boolean)";
const TARGET_UPDATE_COMMAND_LIST: &str = "System.Void RemoteAdmin.QueryProcessor::TargetUpdateCommandList(RemoteAdmin.QueryProcessor/CommandData[])";
const TARGET_SYNC_GAMEPLAY_DATA: &str = "System.Void RemoteAdmin.QueryProcessor::TargetSyncGameplayData(Mirror.NetworkConnection,System.Boolean)";

/// `ServerRoles.SetColor`: the colour every unknown or empty one falls back to.
const DEFAULT_COLOR: &str = "default";
/// `SetGroup`: a group with this colour has no badge.
const NO_BADGE_COLOR: &str = "none";

/// `RateLimitCreator` "commands": 150 uses per 3 s by default (`ratelimit_commands_*`).
pub const COMMANDS_RATE_LIMIT: (u32, f64) = (150, 3.0);

/// `ServerRoles.BadgePreferences`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BadgePreferences {
    #[default]
    NoPreference,
    PreferGlobal,
    PreferLocal,
}

/// `ServerRoles.BadgeVisibilityPreferences`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BadgeVisibility {
    #[default]
    NoPreference,
    Visible,
    Hidden,
}

/// `ServerRoles.NamedColor`, from `data/world/server_roles.json`.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct NamedColor {
    pub name: String,
    pub color_hex: String,
    #[serde(default)]
    pub restricted: bool,
}

#[derive(Deserialize)]
struct ServerRolesFile {
    named_colors: Vec<NamedColor>,
}

/// Loads the badge colours of the player prefab's `ServerRoles`.
pub fn load_named_colors(path: &Path) -> Result<Vec<NamedColor>, Box<dyn std::error::Error>> {
    let file: ServerRolesFile = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    Ok(file.named_colors)
}

/// `RateLimit`: `allowed` uses per `window` seconds.
#[derive(Clone, Copy, Debug, Default)]
struct RateLimit {
    usages: u32,
    since: f64,
}

/// One player's `ServerRoles` (and the `QueryProcessor` state that follows it).
#[derive(Clone, Debug, Default)]
pub struct AdminPlayer {
    /// `ServerRoles.Group`, by its key in `config_remoteadmin.txt`.
    pub group: Option<UserGroup>,
    /// `ServerRoles.Permissions`.
    pub permissions: u64,
    global_perms: u64,
    pub(crate) permission_mask: Option<u64>,
    /// `ServerRoles.RemoteAdmin`.
    pub remote_admin: bool,
    /// `ServerRoles.AdminChatPerms`.
    pub admin_chat: bool,
    /// `ServerRoles.BadgeCover`.
    pub badge_cover: bool,
    /// `MyText` (`_myText`).
    pub text: Option<String>,
    /// `MyColor` (`_myColor`).
    pub color: String,
    /// `HiddenBadge`.
    pub hidden_badge: Option<String>,
    /// `GlobalHidden`.
    pub global_hidden: bool,
    /// `UserBadgePreferences`.
    pub badge_preferences: BadgePreferences,
    pub global_visibility: BadgeVisibility,
    pub local_visibility: BadgeVisibility,
    /// `QueryProcessor.GameplayData`.
    pub gameplay_data: bool,
    /// `QueryProcessor._commandsSynced`.
    commands_synced: bool,
    /// `ServerRoles._lastRealIdPerm`.
    last_real_id_perm: bool,
    rate_limit: RateLimit,
}

impl AdminPlayer {
    pub fn effective_permissions(&self) -> u64 {
        (self.permissions | self.global_perms) & self.permission_mask.unwrap_or(u64::MAX)
    }

    /// `ServerRoles.KickPower`: the group's.
    pub fn kick_power(&self) -> u8 {
        self.group.as_ref().map_or(0, |g| g.kick_power)
    }
}

/// `PlayerAuthenticationManager.RemoteAdminGlobalAccess` via the validated badge.
/// A temporary command mask can delegate permissions but does not delegate the signed identity.
pub(crate) fn may_globally_moderate(ctx: &Ctx, sender: &Sender) -> bool {
    let Some(conn) = sender.conn() else {
        return false;
    };
    ctx.auth.settings.online_mode
        && ctx.auth.has_encryption_key(conn)
        && ctx
            .auth
            .badge(conn)
            .is_some_and(|badge| badge.claims.management || badge.claims.global_banning)
        && ctx
            .roles
            .get(conn)
            .is_some_and(|player| player.permission_mask.is_none())
}

/// `ServerRoles` of every player.
#[derive(Default)]
pub struct ServerRoles {
    players: HashMap<ConnectionId, AdminPlayer>,
    named_colors: Vec<NamedColor>,
    /// `ratelimit_commands_threshold` / `_window`.
    pub rate_limit: (u32, f64),
    /// `ratelimit_kick`.
    pub rate_limit_kick: bool,
    /// Optional metric registry (counts dropped commands only).
    pub metrics: Option<std::sync::Arc<sl_metrics::Metrics>>,
}

impl ServerRoles {
    pub fn new(named_colors: Vec<NamedColor>) -> Self {
        Self {
            players: HashMap::new(),
            named_colors,
            rate_limit: COMMANDS_RATE_LIMIT,
            rate_limit_kick: true,
            metrics: None,
        }
    }

    pub fn get(&self, conn: ConnectionId) -> Option<&AdminPlayer> {
        self.players.get(&conn)
    }

    pub fn get_mut(&mut self, conn: ConnectionId) -> Option<&mut AdminPlayer> {
        self.players.get_mut(&conn)
    }

    pub fn on_player_added(&mut self, conn: ConnectionId) {
        self.players.insert(
            conn,
            AdminPlayer {
                color: DEFAULT_COLOR.to_owned(),
                ..Default::default()
            },
        );
    }

    pub fn on_disconnected(&mut self, conn: ConnectionId) {
        self.players.remove(&conn);
    }

    /// The scene reloads with the round; players get new objects.
    pub fn clear(&mut self) {
        self.players.clear();
    }

    pub fn named_color(&self, name: &str) -> Option<&NamedColor> {
        self.named_colors.iter().find(|c| c.name == name)
    }

    /// `RateLimit.CanExecute` for the "commands" limit. `false` drops the message.
    pub fn allow_command(&mut self, conn: ConnectionId, now: f64) -> bool {
        let (allowed, window) = self.rate_limit;
        let Some(p) = self.players.get_mut(&conn) else {
            return false;
        };
        let limit = &mut p.rate_limit;
        if window >= 0.0 && now - limit.since > window {
            limit.usages = 1;
            limit.since = now;
            return true;
        }
        if limit.usages >= allowed {
            if let Some(m) = &self.metrics {
                m.rate_limited.inc();
            }
            return false;
        }
        limit.usages += 1;
        true
    }

    /// `ServerRoles.GetColoredRoleString`.
    pub fn colored_role_string(&self, conn: ConnectionId) -> String {
        let Some(p) = self.players.get(&conn) else {
            return String::new();
        };
        let (Some(text), Some(color)) = (p.text.as_deref(), self.named_color(&p.color)) else {
            return String::new();
        };
        if text.is_empty() || color.restricted || has_not_allowed_text(text) {
            return String::new();
        }
        format!("<color=#{}>{text}</color>", color.color_hex)
    }
}

/// `ServerRoles.HasNotAllowedText`.
fn has_not_allowed_text(text: &str) -> bool {
    ["[", "]", "<", ">", "\\u003c", "\\u003e"]
        .iter()
        .any(|s| text.contains(s))
}

fn send_target_rpc(
    ctx: &mut Ctx,
    owner: ConnectionId,
    to: ConnectionId,
    script: &str,
    signature: &str,
    payload: Vec<u8>,
) {
    let (Some(handle), Some(component)) = (
        ctx.players.get(owner),
        ctx.players.factory.component_index(script),
    ) else {
        return;
    };
    let call = RemoteCall {
        net_id: handle.net_id,
        component_index: component,
        function_hash: function_hash(signature),
        payload,
    };
    ctx.world
        .send_target_rpc(ctx.server, call, Some(to), RELIABLE, ctx.now);
}

/// `RpcResetFixed`: every observer forgets the hidden badge they were shown.
fn rpc_reset_fixed(ctx: &mut Ctx, conn: ConnectionId) {
    let (Some(handle), Some(component)) = (
        ctx.players.get(conn),
        ctx.players.factory.component_index(SERVER_ROLES),
    ) else {
        return;
    };
    let call = RemoteCall {
        net_id: handle.net_id,
        component_index: component,
        function_hash: function_hash(RPC_RESET_FIXED),
        payload: Vec::new(),
    };
    ctx.world
        .send_rpc(ctx.server, call, true, RELIABLE, ctx.now);
}

/// `TargetSetHiddenRole(connection, role)` on `owner`'s object, sent to `to`. The payload
/// is the raw badge text: the client applies `TranslateGlobalBadge` and appends the
/// localized "(hidden)" itself, so no translation happens on the server here.
fn target_set_hidden_role(ctx: &mut Ctx, owner: ConnectionId, to: ConnectionId, role: &str) {
    let mut w = NetworkWriter::new();
    w.write_string(Some(role));
    send_target_rpc(
        ctx,
        owner,
        to,
        SERVER_ROLES,
        TARGET_SET_HIDDEN_ROLE,
        w.into_bytes(),
    );
}

fn sync_badge(ctx: &mut Ctx, conn: ConnectionId) {
    let Some(p) = ctx.roles.get(conn) else {
        return;
    };
    let (text, color) = (p.text.clone(), p.color.clone());
    let Some(handle) = ctx.players.get(conn) else {
        return;
    };
    if let Some(object) = ctx.world.get_mut(handle.net_id) {
        let f = &ctx.players.factory;
        // The setters only fail on a malformed template, which PlayerFactory::new rules out.
        let _ = f.set(object, SERVER_ROLES, "_myText", json!(text));
        let _ = f.set(object, SERVER_ROLES, "_myColor", json!(color));
    }
}

/// `ServerRoles.SetText` then `SetColor` on the server, with the checks `ServerRoles.Update`
/// applies on the next frames: a restricted colour without a signed global badge falls back
/// to the default one, and text with brackets or tags is removed.
pub fn set_badge(ctx: &mut Ctx, conn: ConnectionId, text: Option<&str>, color: Option<&str>) {
    let text = text.filter(|t| !t.is_empty()).map(str::to_owned);
    let mut color = color
        .filter(|c| !c.is_empty())
        .unwrap_or(DEFAULT_COLOR)
        .to_owned();
    if ctx.roles.named_color(&color).is_none_or(|c| c.restricted) {
        color = DEFAULT_COLOR.to_owned();
    }
    let text = text.filter(|t| !has_not_allowed_text(t));
    if let Some(p) = ctx.roles.get_mut(conn) {
        p.text = text;
        p.color = color;
    }
    sync_badge(ctx, conn);
}

/// `ServerRoles.RefreshPermissions`: the group `config_remoteadmin.txt` assigns to the
/// player's user id.
pub fn refresh_permissions(ctx: &mut Ctx, conn: ConnectionId, disp: bool) {
    let Some(user_id) = ctx.auth.user_id(conn).map(str::to_owned) else {
        return;
    };
    if let Some(group) = ctx.data.permissions.user_group(&user_id).cloned() {
        set_group(ctx, conn, Some(group), false, disp);
    } else if ctx.auth.badge(conn).is_some() {
        finalize_set_group(ctx, conn);
    }
}

/// `ServerRoles.SetGroup`.
pub fn set_group(
    ctx: &mut Ctx,
    conn: ConnectionId,
    group: Option<UserGroup>,
    by_admin: bool,
    disp: bool,
) {
    if ctx.roles.get(conn).is_none() {
        return;
    }
    let Some(group) = group else {
        if let Some(p) = ctx.roles.get_mut(conn) {
            p.remote_admin = false;
            p.permissions = 0;
            p.global_hidden = false;
            p.group = None;
            p.badge_cover = false;
        }
        set_badge(ctx, conn, None, None);
        rpc_reset_fixed(ctx, conn);
        finalize_set_group(ctx, conn);
        ctx.game_console(
            conn,
            "Your local permissions has been revoked by server administrator.",
            "red",
        );
        return;
    };
    ctx.game_console(
        conn,
        if by_admin {
            "Updating your group on server (set by server administrator)..."
        } else {
            "Updating your group on server (local permissions)..."
        },
        "cyan",
    );
    let permissions = group.permissions;
    let ra = permissions != 0 && ctx.data.permissions.is_ra_permitted(permissions);
    if let Some(p) = ctx.roles.get_mut(conn) {
        p.group = Some(group.clone());
        p.badge_cover = group.cover;
        p.permissions = permissions;
    }
    if ra {
        ctx.auth.reset_password_attempts(conn);
        ctx.game_console(
            conn,
            if by_admin {
                "Your remote admin access has been granted (set by server administrator)."
            } else {
                "Your remote admin access has been granted (local permissions)."
            },
            "cyan",
        );
    }
    let logged = ctx.logged_name(conn);
    ctx.server_log(
        Module::Permissions,
        &format!("{logged} has been assigned to group {}.", group.badge_text),
        LogType::ConnectionUpdate,
    );
    if group.badge_color == NO_BADGE_COLOR {
        rpc_reset_fixed(ctx, conn);
        finalize_set_group(ctx, conn);
        return;
    }
    let p = ctx.roles.get(conn).cloned().unwrap_or_default();
    let hidden = (p.local_visibility == BadgeVisibility::Hidden && !disp)
        || (group.hidden_by_default && !disp && p.local_visibility != BadgeVisibility::Visible);
    if hidden {
        if let Some(p) = ctx.roles.get_mut(conn) {
            p.badge_cover = p.badge_preferences == BadgePreferences::PreferLocal;
        }
        if p.text.as_deref().is_some_and(|t| !t.is_empty()) {
            finalize_set_group(ctx, conn);
            return;
        }
        set_badge(ctx, conn, None, Some(DEFAULT_COLOR));
        if let Some(p) = ctx.roles.get_mut(conn) {
            p.global_hidden = false;
            p.hidden_badge = Some(group.badge_text.clone());
        }
        refresh_hidden_tag(ctx, conn);
        target_set_hidden_role(ctx, conn, conn, &group.badge_text);
        ctx.game_console(
            conn,
            if by_admin {
                "Your role has been granted to you (set by server administrator), but it's hidden. Use \"showtag\" command in the game console to show your server badge."
            } else {
                "Your role has been granted, but it's hidden. Use \"showtag\" command in the game console to show your server badge."
            },
            if by_admin { "cyan" } else { "yellow" },
        );
    } else {
        if let Some(p) = ctx.roles.get_mut(conn) {
            p.hidden_badge = None;
            p.global_hidden = false;
        }
        rpc_reset_fixed(ctx, conn);
        set_badge(ctx, conn, Some(&group.badge_text), Some(&group.badge_color));
        ctx.game_console(
            conn,
            &format!(
                "Your role \"{}\" with color {} has been granted to you ({}).",
                group.badge_text,
                group.badge_color,
                if by_admin {
                    "set by server administrator"
                } else {
                    "local permissions"
                }
            ),
            "cyan",
        );
    }
    finalize_set_group(ctx, conn);
}

/// `ServerRoles.FinalizeSetGroup`.
pub fn finalize_set_group(ctx: &mut Ctx, conn: ConnectionId) {
    refresh_global_badge(ctx, conn);
    let Some(p) = ctx.roles.get(conn) else {
        return;
    };
    let permissions = p.effective_permissions();
    let remote_admin = ctx.data.permissions.is_ra_permitted(permissions);
    let admin_chat = sl_admin::PermissionsHandler::is_permitted(permissions, perm::ADMIN_CHAT);
    let gameplay_data =
        sl_admin::PermissionsHandler::is_permitted(permissions, perm::GAMEPLAY_DATA);
    if let Some(p) = ctx.roles.get_mut(conn) {
        p.remote_admin = remote_admin;
        p.admin_chat = admin_chat;
    }
    set_gameplay_data(ctx, conn, gameplay_data);
    set_remote_admin(ctx, conn, remote_admin);
    send_real_ids(ctx, conn);
    let view_local =
        sl_admin::PermissionsHandler::is_permitted(permissions, perm::VIEW_HIDDEN_BADGES);
    let view_global =
        sl_admin::PermissionsHandler::is_permitted(permissions, perm::VIEW_HIDDEN_GLOBAL_BADGES);
    if view_local || view_global {
        let others: Vec<(ConnectionId, String, bool)> = ctx
            .join_order
            .iter()
            .filter_map(|c| {
                let p = ctx.roles.get(*c)?;
                let badge = p.hidden_badge.clone().filter(|b| !b.is_empty())?;
                Some((*c, badge, p.global_hidden))
            })
            .collect();
        for (other, badge, global) in others {
            if (!global || view_global) && (global || view_local) {
                target_set_hidden_role(ctx, other, conn, &badge);
            }
        }
        ctx.game_console(
            conn,
            if view_local && view_global {
                "Hidden badges (local and global) have been displayed for you (if there are any)."
            } else if view_local {
                "Hidden badges (local only) have been displayed for you (if there are any)."
            } else {
                "Hidden badges (global only) have been displayed for you (if there are any)."
            },
            "gray",
        );
    }
}

fn refresh_global_badge(ctx: &mut Ctx, conn: ConnectionId) {
    use sl_auth::badge::{StaffAccess, global_perms};

    let Some(badge) = ctx.auth.badge(conn) else {
        return;
    };
    let Some(player) = ctx.roles.get_mut(conn) else {
        return;
    };
    let settings = &ctx.auth.settings;
    let handler = &ctx.data.permissions;
    let access = StaffAccess {
        northwood: handler.northwood_access(),
        staff: handler.staff_access(),
        managers: handler.managers_access(),
        banning_team: handler.banning_team_access(),
    };
    player.global_perms = global_perms(
        &badge.claims,
        settings.verified,
        access,
        handler.full_perm(),
    );

    if !badge.claims.has_badge() {
        return;
    }
    let default_hidden = match badge.claims.badge_type {
        0 => settings.hide_patreon_badges_by_default && !settings.verified,
        1 => settings.hide_staff_badges_by_default,
        2 => settings.hide_management_badges_by_default,
        3 => true,
        _ => false,
    };
    let hidden = match player.global_visibility {
        BadgeVisibility::Visible => false,
        BadgeVisibility::Hidden => true,
        BadgeVisibility::NoPreference => badge.hidden_by_player || default_hidden,
    };
    let covered = player.group.is_some()
        && player.badge_cover
        && player.badge_preferences != BadgePreferences::PreferGlobal;
    let show = !hidden && !covered;
    let update_hidden = if hidden && !covered {
        let changed = !player.global_hidden
            || player.hidden_badge.as_deref() != badge.claims.badge_text.as_deref();
        player.global_hidden = true;
        player.hidden_badge.clone_from(&badge.claims.badge_text);
        changed
    } else {
        if player.global_hidden {
            player.hidden_badge = None;
        }
        player.global_hidden = false;
        false
    };
    let Some(handle) = ctx.players.get(conn) else {
        return;
    };
    let mut changed_badge = false;
    if let Some(object) = ctx.world.get_mut(handle.net_id) {
        let token = if show {
            badge.signed.token.as_str()
        } else {
            ""
        };
        let signature = if show {
            badge.signed.signature.as_str()
        } else {
            ""
        };
        let factory = &ctx.players.factory;
        let _ = factory.set(
            object,
            SERVER_ROLES,
            "GlobalBadgeSignature",
            json!(signature),
        );
        changed_badge = factory
            .set(object, SERVER_ROLES, "GlobalBadge", json!(token))
            .unwrap_or_default();
    }
    if changed_badge && show {
        rpc_reset_fixed(ctx, conn);
    }
    if update_hidden {
        refresh_hidden_tag(ctx, conn);
    }
}

/// `ServerRoles.OpenRemoteAdmin` / `TargetSetRemoteAdmin(false)`: opening also sends the
/// command list once (`QueryProcessor.SyncCommandsToClient`).
fn set_remote_admin(ctx: &mut Ctx, conn: ConnectionId, open: bool) {
    let mut w = NetworkWriter::new();
    w.write_bool(open);
    send_target_rpc(
        ctx,
        conn,
        conn,
        SERVER_ROLES,
        TARGET_SET_REMOTE_ADMIN,
        w.into_bytes(),
    );
    if !open {
        return;
    }
    let first = ctx.roles.get_mut(conn).is_some_and(|p| {
        let first = !p.commands_synced;
        p.commands_synced = true;
        first
    });
    if first {
        let mut w = NetworkWriter::new();
        ctx.handlers.remote_admin.write_command_list(&mut w);
        send_target_rpc(
            ctx,
            conn,
            conn,
            QUERY_PROCESSOR,
            TARGET_UPDATE_COMMAND_LIST,
            w.into_bytes(),
        );
    }
}

/// `QueryProcessor.GameplayData` setter: synced with `TargetSyncGameplayData` on the next
/// update, here at once.
pub fn set_gameplay_data(ctx: &mut Ctx, conn: ConnectionId, value: bool) {
    if let Some(p) = ctx.roles.get_mut(conn) {
        p.gameplay_data = value;
    }
    // Mirrored for the role sync, which sees the `Overwatch` role as `Spectator` without it.
    ctx.session.set_gameplay_data(conn, value);
    let mut w = NetworkWriter::new();
    w.write_bool(value);
    send_target_rpc(
        ctx,
        conn,
        conn,
        QUERY_PROCESSOR,
        TARGET_SYNC_GAMEPLAY_DATA,
        w.into_bytes(),
    );
}

/// The permissions `SendRealIds` / `RefreshRealId` require (any of them), as the C# writes
/// them: `18007046`.
pub const REAL_ID_PERMISSIONS: u64 = perm::BANNING_UP_TO_DAY
    | perm::LONG_TERM_BANNING
    | perm::SET_GROUP
    | perm::PLAYERS_MANAGEMENT
    | perm::PERMISSIONS_MANAGEMENT
    | perm::VIEW_HIDDEN_BADGES
    | perm::PLAYER_SENSITIVE_DATA_ACCESS
    | perm::VIEW_HIDDEN_GLOBAL_BADGES;

/// `ServerRoles.SendRealIds`: an admin who may see user ids gets every player's real id
/// (`PlayerAuthenticationManager.TargetSetRealId`); losing the permission clears them.
fn send_real_ids(ctx: &mut Ctx, conn: ConnectionId) {
    let allowed = ctx.roles.get(conn).is_some_and(|p| {
        sl_admin::PermissionsHandler::is_permitted(p.effective_permissions(), REAL_ID_PERMISSIONS)
    });
    let last = ctx.roles.get(conn).is_some_and(|p| p.last_real_id_perm);
    if !allowed && !last {
        return;
    }
    if let Some(p) = ctx.roles.get_mut(conn) {
        p.last_real_id_perm = allowed;
    }
    let targets: Vec<ConnectionId> = ctx.join_order.to_vec();
    for target in targets {
        let id = if allowed {
            ctx.auth.user_id(target).map(str::to_owned)
        } else {
            None
        };
        ctx.auth.target_set_real_id(
            ctx.players,
            ctx.world,
            ctx.server,
            target,
            conn,
            id.as_deref(),
            ctx.now,
        );
    }
}

/// `ServerRoles.RefreshRealId`: a new player's real id for every admin allowed to see it.
pub fn refresh_real_id(ctx: &mut Ctx, conn: ConnectionId) {
    let Some(id) = ctx.auth.user_id(conn).map(str::to_owned) else {
        return;
    };
    let admins: Vec<ConnectionId> = ctx
        .join_order
        .iter()
        .copied()
        .filter(|c| {
            ctx.roles.get(*c).is_some_and(|p| {
                sl_admin::PermissionsHandler::is_permitted(
                    p.effective_permissions(),
                    REAL_ID_PERMISSIONS,
                )
            })
        })
        .collect();
    for admin in admins {
        ctx.auth.target_set_real_id(
            ctx.players,
            ctx.world,
            ctx.server,
            conn,
            admin,
            Some(&id),
            ctx.now,
        );
    }
}

/// `ServerRoles.RefreshHiddenTag`: the hidden badge to everyone allowed to see it.
pub fn refresh_hidden_tag(ctx: &mut Ctx, conn: ConnectionId) {
    let Some(p) = ctx.roles.get(conn) else {
        return;
    };
    let (badge, global) = (p.hidden_badge.clone().unwrap_or_default(), p.global_hidden);
    let viewers: Vec<ConnectionId> = ctx
        .join_order
        .iter()
        .copied()
        .filter(|c| {
            ctx.roles.get(*c).is_some_and(|v| {
                let local = sl_admin::PermissionsHandler::is_permitted(
                    v.effective_permissions(),
                    perm::VIEW_HIDDEN_BADGES,
                );
                let global_ok = sl_admin::PermissionsHandler::is_permitted(
                    v.effective_permissions(),
                    perm::VIEW_HIDDEN_GLOBAL_BADGES,
                );
                (!global || global_ok) && (global || local)
            })
        })
        .collect();
    for viewer in viewers {
        target_set_hidden_role(ctx, conn, viewer, &badge);
    }
}

/// `ServerRoles.TranslateGlobalBadge`: a `[bracketed]` badge whose text is a line of the
/// English `Badges.txt` is shown as the localized line (the server reads `en`). Anything
/// else is returned unchanged. The result is rich-text sanitized as the C# does.
pub fn translate_global_badge(
    translations: Option<&crate::translations::Translations>,
    badge: &str,
    hidden: bool,
) -> String {
    let text = if hidden {
        badge
    } else {
        match badge.strip_prefix('[').and_then(|b| b.strip_suffix(']')) {
            Some(inner) => inner,
            None => return badge.to_owned(),
        }
    };
    let Some(translations) = translations else {
        return badge.to_owned();
    };
    let Some(lines) = translations.fallback_lines("Badges") else {
        return badge.to_owned();
    };
    let Some(index) = lines.iter().position(|l| l == text) else {
        return badge.to_owned();
    };
    let localized = translations.get("Badges", index, text);
    let content = if hidden {
        localized
    } else {
        format!("[{localized}]")
    };
    super::text::sanitize_rich_text(&content, "", "")
}

/// `ServerRoles.RefreshLocalTag` (`showtag`): the group again, shown.
pub fn refresh_local_tag(ctx: &mut Ctx, conn: ConnectionId) {
    if let Some(p) = ctx.roles.get_mut(conn) {
        p.hidden_badge = None;
        p.global_hidden = false;
    }
    rpc_reset_fixed(ctx, conn);
    refresh_permissions(ctx, conn, true);
}

/// `ServerRoles.TryHideTag` (`hidetag`) for a local badge; false when there is nothing to
/// hide.
pub fn try_hide_tag(ctx: &mut Ctx, conn: ConnectionId) -> bool {
    let Some(p) = ctx.roles.get(conn) else {
        return false;
    };
    let Some(text) = p.text.clone().filter(|t| !t.is_empty()) else {
        // A global badge or the bypass-bans flag would be handled here; neither is ported.
        return false;
    };
    // GlobalSet: without a global badge, a [bracketed] text counts as global.
    let global = text.starts_with('[') && text.ends_with(']');
    if let Some(p) = ctx.roles.get_mut(conn) {
        p.global_hidden = global;
        p.hidden_badge = Some(text);
    }
    set_badge(ctx, conn, None, None);
    refresh_hidden_tag(ctx, conn);
    true
}

/// `CmdSetLocalTagPreferences`. False for a payload that does not deserialize.
pub fn on_tag_preferences(ctx: &mut Ctx, conn: ConnectionId, payload: &[u8]) -> bool {
    let mut r = NetworkReader::new(payload);
    let (Ok(user), Ok(global), Ok(local), Ok(refresh)) =
        (r.read_i32(), r.read_i32(), r.read_i32(), r.read_bool())
    else {
        return false;
    };
    let badge = match user {
        1 => BadgePreferences::PreferGlobal,
        2 => BadgePreferences::PreferLocal,
        _ => BadgePreferences::NoPreference,
    };
    let visibility = |v: i32| match v {
        1 => BadgeVisibility::Visible,
        2 => BadgeVisibility::Hidden,
        _ => BadgeVisibility::NoPreference,
    };
    let local = visibility(local);
    let Some(p) = ctx.roles.get_mut(conn) else {
        return true;
    };
    p.badge_preferences = badge;
    p.global_visibility = visibility(global);
    p.local_visibility = local;
    if refresh && p.group.is_some() {
        refresh_local_tag(ctx, conn);
        if local == BadgeVisibility::Hidden {
            try_hide_tag(ctx, conn);
        }
    }
    if refresh {
        refresh_global_badge(ctx, conn);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_command_mask_restricts_local_and_global_rights() {
        let mut player = AdminPlayer {
            permissions: perm::FACILITY_MANAGEMENT,
            global_perms: perm::SET_GROUP,
            permission_mask: Some(perm::FACILITY_MANAGEMENT),
            ..Default::default()
        };
        assert_eq!(player.effective_permissions(), perm::FACILITY_MANAGEMENT);
        player.permission_mask = None;
        assert_eq!(
            player.effective_permissions(),
            perm::FACILITY_MANAGEMENT | perm::SET_GROUP
        );
    }

    #[test]
    fn real_id_permissions_match_the_csharp_constant() {
        assert_eq!(REAL_ID_PERMISSIONS, 18_007_046);
    }

    #[test]
    fn bracketed_text_is_not_allowed() {
        assert!(has_not_allowed_text("[Owner]"));
        assert!(has_not_allowed_text("a<b"));
        assert!(!has_not_allowed_text("Owner"));
    }

    #[test]
    fn rate_limit_window() {
        let mut roles = ServerRoles::new(Vec::new());
        roles.rate_limit = (2, 3.0);
        roles.on_player_added(1);
        assert!(roles.allow_command(1, 10.0));
        assert!(roles.allow_command(1, 10.5));
        assert!(!roles.allow_command(1, 11.0));
        assert!(roles.allow_command(1, 13.5));
    }

    #[test]
    fn global_badge_translation_matches_the_fallback_lines() {
        let dir = std::env::temp_dir().join(format!("slrusted-badge-tr-{}", std::process::id()));
        let en = dir.join("en");
        std::fs::create_dir_all(&en).unwrap();
        std::fs::write(en.join("Badges.txt"), "Northwood Staff\nStudio Director\n").unwrap();
        let t = crate::translations::Translations::load(&dir, "en").unwrap();
        // A known bracketed badge is translated and re-bracketed.
        assert_eq!(
            translate_global_badge(Some(&t), "[Northwood Staff]", false),
            "[Northwood Staff]"
        );
        // Hidden form: no brackets, sanitized.
        assert_eq!(
            translate_global_badge(Some(&t), "Northwood Staff", true),
            "Northwood Staff"
        );
        // Unknown text and non-bracketed text pass through unchanged.
        assert_eq!(
            translate_global_badge(Some(&t), "[Someone Else]", false),
            "[Someone Else]"
        );
        assert_eq!(
            translate_global_badge(Some(&t), "Northwood Staff", false),
            "Northwood Staff"
        );
        // Without translations nothing changes.
        assert_eq!(
            translate_global_badge(None, "[Northwood Staff]", false),
            "[Northwood Staff]"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
