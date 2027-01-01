//! `CommandSystem.Commands.Shared` and `CommandSystem.Commands.Console`: the commands the
//! Remote Admin, the server console and the game console share, and the console-only ones.
//!
//! Unity rendering commands remain local to the game client.

use std::sync::atomic::{AtomicBool, Ordering};

use sl_admin::PermissionsHandler;
use sl_admin::config_file::GAME_VERSION;
use sl_admin::logs::{LogType, Module};
use sl_admin::permissions::{PERMISSION_CODES, perm, permission_type, permission_type_color};

use super::Entry;
use crate::admin::command::{CommandDef, Outcome, Registry};
use crate::admin::text::{format_arguments, parse_bool};
use crate::admin::{Ctx, NextRoundAction, Sender, ServerInfo, roles};
use crate::roles::{role, role_display_name, role_name};

pub fn commands() -> Vec<Entry> {
    vec![
        Entry::new(
            "QueryCommand",
            CommandDef::new("query", "Manages query client connections.", query)
                .usage(&["kickall (optional)"]),
        ),
        Entry::new(
            "DisconnectCommand",
            CommandDef::new("disconnect", "Disconnect from server.", disconnect)
                .aliases(&["dc"]),
        ),
        Entry::new(
            "ReloadTranslationsCommand",
            CommandDef::new(
                "reloadtranslations",
                "Reloads game translations",
                reload_translations,
            ),
        ),
        Entry::new(
            "HelloCommand",
            CommandDef::new("hello", "Hi!", hello),
        ),
        Entry::new(
            "ForceStartCommand",
            CommandDef::new("forcestart", "Forces the round to start.", force_start)
                .aliases(&["fs", "rs", "start", "roundstart"]),
        ),
        Entry::new(
            "HelpCommand",
            CommandDef::new(
                "help",
                "Returns all commands with their descriptions and aliases or displays help for specified command.",
                help,
            )
            .usage(&["Command (Optional)"]),
        ),
        Entry::new(
            "PlayersCommand",
            CommandDef::new("players", "Displays a list of all players.", players)
                .aliases(&["pl", "list"]),
        ),
        Entry::new(
            "QuitCommand",
            CommandDef::new("quit", "Quit the game.", quit).aliases(&["exit", "stop"]),
        ),
        Entry::new(
            "NextRoundCommand",
            CommandDef::new(
                "nextround",
                "Manages server behavior when the current round ends.",
                next_round,
            )
            .aliases(&["nr"]),
        ),
        Entry::new(
            "RestartNextRoundCommand",
            CommandDef::new(
                "restartnextround",
                "Restarts the server after the current round is finished.",
                restart_next_round,
            )
            .aliases(&["rnr"]),
        ),
        Entry::new(
            "StopNextRoundCommand",
            CommandDef::new(
                "stopnextround",
                "Stops the server after the next round.",
                stop_next_round,
            )
            .aliases(&["snr"])
            .usage(&["Port number to redirect players (Optional)"]),
        ),
        Entry::new(
            "RedirectCommand",
            CommandDef::new(
                "redirect",
                "Shutdowns the server and redirects all the players to a server on another port.",
                redirect,
            )
            .aliases(&["rstop", "rexit", "rquit"])
            .usage(&["port number"]),
        ),
        Entry::new(
            "SoftRestartCommand",
            CommandDef::new(
                "softrestart",
                "Restarts the server, but tells all the players to reconnect after the restart.",
                soft_restart,
            )
            .aliases(&["srestart", "sr"]),
        ),
        Entry::new(
            "RidListCommand",
            CommandDef::new(
                "ridlist",
                "Displays a list of all room ids.",
                rid_list,
            )
            .aliases(&["rids"]),
        ),
        Entry::new(
            "UptimeRoundsCommand",
            CommandDef::new("uptime", "Displays the uptime of the game.", uptime)
                .aliases(&["rounds"]),
        ),
        Entry::new(
            "TpsCommand",
            CommandDef::new(
                "tps",
                "Returns information about server current tps / max tps",
                tps,
            ),
        ),
        Entry::new(
            "PingCommand",
            CommandDef::new("ping", "Pong!", ping),
        ),
        Entry::new(
            "WikiCommand",
            CommandDef::new(
                "wiki",
                "Opens RA help page on the game wiki.",
                wiki,
            ),
        ),
        Entry::new(
            "EchoCommand",
            CommandDef::new("echo", "Echoes the input back to the sender.", echo).hidden(),
        ),
        Entry::new(
            "NoopCommand",
            CommandDef::new(
                "noop",
                "Technical command that doesn't do anything (noop = no operation).",
                noop,
            )
            .hidden(),
        ),
        Entry::new(
            "BuildInfoCommand",
            CommandDef::new(
                "buildinfo",
                "Displays information about the current build.",
                build_info,
            )
            .aliases(&["v", "ver", "version"]),
        ),
        Entry::new(
            "VersionCommand",
            CommandDef::new("version", "Returns the version of the server.", version),
        ),
        Entry::new(
            "IpCommand",
            CommandDef::new("ip", "Returns the IP seen by the Central Server.", reported_ip)
                .aliases(&["whatismyip", "myip"]),
        ),
        Entry::new(
            "NetworkStatusCommand",
            CommandDef::new("networkstatus", "Shows the dedicated server network state.", network_status)
                .aliases(&["netstat", "networkstat", "netstatus", "netstats"])
                .hidden(),
        ),
        Entry::new(
            "AudioPoolDebug",
            CommandDef::new("audiopooldebug", "Reports Unity audio pool availability.", audio_pool_debug)
                .aliases(&["audiopoolingdebug"])
                .usage(&["Force refresh (bool, Optional)"]),
        ),
        Entry::new(
            "AccuracyStatsCommand",
            CommandDef::new(
                "accuracystats",
                "Replaces gun crosshair with one that displays current inaccuracy.",
                accuracy_stats,
            )
            .aliases(&["accstats", "inaccstats", "inaccuracystats", "statsacc", "statsinacc"]),
        ),
        Entry::new(
            "PauseCullingCommand",
            CommandDef::new(
                "pauseculling",
                "Toggles the culling system's pause on or off.",
                pause_culling,
            )
            .aliases(&["cullingpause"]),
        ),
        Entry::new(
            "BufferSizeCommand",
            CommandDef::new(
                "buffer",
                "Returns TcpConsole buffers sizes.",
                buffer_size,
            )
            .aliases(&["bs"]),
        ),
        Entry::new(
            "HttpInfoCommand",
            CommandDef::new(
                "httpinfo",
                "Returns information about the currently used HTTP handling",
                http_info,
            )
            .aliases(&["httpconfig", "httpconfiguration"]),
        ),
        Entry::new(
            "IdCommand",
            CommandDef::new("id", "Displays your current player ID.", id_command)
                .aliases(&["myid"]),
        ),
        Entry::new(
            "PrrCommand",
            CommandDef::new("prr", "TcpConsole buffers debug command", prr_command).hidden(),
        ),
        Entry::new(
            "ContactCommand",
            CommandDef::new(
                "contact",
                "Return the contact email address of the server.",
                contact,
            ),
        ),
        Entry::new(
            "Shared.SrvCfgCommand",
            CommandDef::new("srvcfg", "Displays the server config.", srvcfg),
        ),
        Entry::new(
            "Console.SrvCfgCommand",
            CommandDef::new("srvcfg", "Displays the server config.", srvcfg),
        ),
        Entry::new(
            "RconCommand",
            CommandDef::new(
                "remoteconsole",
                "Runs a command as the server console.",
                remote_console,
            )
            .aliases(&["remoteconsole", "rcon", "sudo"])
            .usage(&["Command"]),
        ),
        Entry::new(
            "ExternalLookupCommand",
            CommandDef::new(
                "externallookup",
                "Internal command for lookups in RA",
                external_lookup,
            )
            .hidden(),
        ),
        Entry::new(
            "RAConfigCommand",
            CommandDef::new("setconfig", "Sets the server configuration.", set_config)
                .aliases(&["sc"])
                .usage(&["Option", "Value"]),
        ),
        Entry::new(
            "ConfigCommand",
            CommandDef::new(
                "config",
                "Allows for config debugging and reloading",
                config,
            )
            .aliases(&["cfg"])
            .usage(&["Reload/Path/Value/Open"])
            .subcommands(config_subcommands),
        ),
        Entry::new(
            "ReloadConfigCommand",
            CommandDef::new(
                "reloadconfig",
                "Reloads all configs.",
                reload_config,
            )
            .aliases(&["rc"]),
        ),
        Entry::new(
            "RefreshCommandsCommand",
            CommandDef::new("refreshcommands", "Reloads all commands.", refresh_commands),
        ),
        Entry::new(
            "PermCommand",
            CommandDef::new("perm", "Lists your permissions.", perm_command),
        ),
        Entry::new(
            "GroupsCommand",
            CommandDef::new("groups", "Lists all defined server groups.", groups),
        ),
        Entry::new(
            "HideTagCommand",
            CommandDef::new("hidetag", "Hides your tag.", hide_tag).aliases(&["htag", "ht"]),
        ),
        Entry::new(
            "ShowTagCommand",
            CommandDef::new("showtag", "Shows your local tag.", show_tag)
                .aliases(&["tag", "stag", "st", "sh"]),
        ),
        Entry::new(
            "GlobalTagCommand",
            CommandDef::new("globaltag", "Shows your global tag.", global_tag)
                .aliases(&["gtag", "gtg", "gt"]),
        ),
        Entry::new(
            "SeedCommand",
            CommandDef::new("seed", "Displays the seed for the current round.", seed),
        ),
        Entry::new(
            "ItemListCommand",
            CommandDef::new("itemlist", "Displays a list of items.", item_list),
        ),
        Entry::new(
            "RoleListCommand",
            CommandDef::new("rolelist", "Display a list of roles.", role_list),
        ),
        Entry::new(
            "IdleCommand",
            CommandDef::new("idle", "Controls server idle mode", idle)
                .aliases(&["i"])
                .usage(&["Enable/Disable/ForceEnable (Optional)"]),
        ),
        Entry::new(
            "ArgsCommand",
            CommandDef::new("args", "Prints all startup args", args),
        ),
        Entry::new(
            "LennyCommand",
            CommandDef::new("lenny", "( \u{0361}° \u{035c}ʖ \u{0361}°)", lenny).hidden(),
        ),
        Entry::new(
            "SLRusted.GiveCardCommand",
            CommandDef::new(
                "givecard",
                "Gives a custom keycard described by a JSON file (SLRusted; CustomKeycardCommand is not ported).",
                give_card,
            )
            .usage(&["PlayerId", "ItemType", "settings.json"]),
        ),
        Entry::new(
            "SLRusted.TeleportCommand",
            CommandDef::new(
                "tp",
                "Teleports a player to a position (SLRusted).",
                teleport,
            )
            .usage(&["PlayerId", "X", "Y", "Z"]),
        ),
        Entry::new(
            "SLRusted.DecontaminationTimeCommand",
            CommandDef::new(
                "decontime",
                "Sets the LCZ decontamination time offset in seconds (SLRusted).",
                decontamination_time,
            )
            .usage(&["Seconds"]),
        ),
        Entry::new(
            "SLRusted.RoleTraceCommand",
            CommandDef::new(
                "role_trace",
                "Controls the local role-change diagnostic trace (SLRusted; off by default).",
                role_trace,
            )
            .usage(&["on|off|clear|show [filter]"]),
        ),
        Entry::new(
            "Console.RoundRestartCommand",
            CommandDef::new("roundrestart", "Restarts the round.", round_restart)
                .aliases(&["rr", "restart"]),
        ),
        Entry::new(
            "SubscribeCommand",
            CommandDef::new("subscribe", "Subscribes you to a data feed.", subscribe)
                .aliases(&["sub"])
                .usage(&["console/log/all"]),
        ),
        Entry::new(
            "UnsubscribeCommand",
            CommandDef::new("unsubscribe", "Unsubscribes you from a data feed.", unsubscribe)
                .aliases(&["unsub"])
                .usage(&["console/log/all"]),
        ),
    ]
}

fn log_subscribed(ctx: &Ctx, sender: &Sender) -> bool {
    match sender {
        Sender::Console => ctx.requests.log_feed_console,
        Sender::Player(conn) => ctx.requests.log_feed_players.contains(conn),
        Sender::Query(q) => ctx
            .requests
            .query_feeds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .since(q.client, true)
            .is_some(),
    }
}

fn console_subscribed(ctx: &Ctx, sender: &Sender) -> bool {
    match sender {
        Sender::Console => false,
        Sender::Player(conn) => ctx.requests.console_feed_players.contains(conn),
        Sender::Query(q) => ctx
            .requests
            .query_feeds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .since(q.client, false)
            .is_some(),
    }
}

fn set_log_subscription(ctx: &mut Ctx, sender: &Sender, on: bool) -> bool {
    match sender {
        Sender::Console => {
            let was = ctx.requests.log_feed_console;
            ctx.requests.log_feed_console = on;
            was
        }
        Sender::Player(conn) => {
            if on {
                ctx.requests.log_feed_players.insert(*conn)
            } else {
                ctx.requests.log_feed_players.remove(conn)
            }
        }
        Sender::Query(q) => {
            let mut feeds = ctx
                .requests
                .query_feeds
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if on {
                feeds.add(q.client, true)
            } else {
                feeds.remove(q.client, true)
            }
        }
    }
}

fn set_console_subscription(ctx: &mut Ctx, sender: &Sender, on: bool) -> bool {
    match sender {
        Sender::Console => false,
        Sender::Player(conn) => {
            if on {
                ctx.requests.console_feed_players.insert(*conn)
            } else {
                ctx.requests.console_feed_players.remove(conn)
            }
        }
        Sender::Query(q) => {
            let mut feeds = ctx
                .requests
                .query_feeds
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if on {
                feeds.add(q.client, false)
            } else {
                feeds.remove(q.client, false)
            }
        }
    }
}

/// `SubscribeCommand`: the `ServerLogs.LiveLogOutput` and `ServerConsole.ConsoleOutputs` feeds.
fn subscribe(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if args.len() != 1 {
        return (
            false,
            "Usage: subscribe <feed>\nAvailable feeds: console/log/all".to_owned(),
        );
    }
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_LOG_LIVE_FEED) {
        return (false, e);
    }
    match args[0].to_ascii_lowercase().as_str() {
        "console" => {
            if console_subscribed(ctx, sender) {
                return (false, "You are already subscribed to this feed.".to_owned());
            }
            if matches!(sender, Sender::Console) {
                return (
                    false,
                    "Console feed is not available for server or client console.".to_owned(),
                );
            }
            if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
                return (false, e);
            }
            set_console_subscription(ctx, sender, true);
            (true, "Subscribed to console feed.".to_owned())
        }
        "log" => {
            if log_subscribed(ctx, sender) {
                return (false, "You are already subscribed to this feed.".to_owned());
            }
            set_log_subscription(ctx, sender, true);
            (true, "Subscribed to log feed.".to_owned())
        }
        "all" => {
            if matches!(sender, Sender::Console) {
                return (
                    false,
                    "Console feed is not available for server or client console.".to_owned(),
                );
            }
            if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
                return (false, e);
            }
            set_console_subscription(ctx, sender, true);
            set_log_subscription(ctx, sender, true);
            (true, "Subscribed to all feeds.".to_owned())
        }
        _ => (false, "Invalid feed name.".to_owned()),
    }
}

/// `UnsubscribeCommand`: no permission check, like the original.
fn unsubscribe(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if args.len() != 1 {
        return (
            false,
            "Usage: unsubscribe <feed>\nAvailable feeds: console/log/all".to_owned(),
        );
    }
    match args[0].to_ascii_lowercase().as_str() {
        "console" => {
            if set_console_subscription(ctx, sender, false) {
                (true, "Unsubscribed from console feed.".to_owned())
            } else {
                (false, "You are not subscribed to that feed.".to_owned())
            }
        }
        "log" => {
            if set_log_subscription(ctx, sender, false) {
                (true, "Unsubscribed from log feed.".to_owned())
            } else {
                (false, "You are not subscribed to that feed.".to_owned())
            }
        }
        "all" => {
            set_console_subscription(ctx, sender, false);
            set_log_subscription(ctx, sender, false);
            (true, "Unsubscribed from all feeds.".to_owned())
        }
        _ => (false, "Invalid feed name.".to_owned()),
    }
}

/// `HelloCommand`.
fn hello(_: &[&str], _: &Sender, _: &mut Ctx) -> Outcome {
    (true, "Hello World!".to_owned())
}

/// `ForceStartCommand`.
fn force_start(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ROUND_EVENTS) {
        return (false, e);
    }
    if ctx.session.round.started() {
        return (
            false,
            "This command can only be ran while in the lobby.".to_owned(),
        );
    }
    let forced = ctx.session.force_start(ctx.world, ctx.now);
    if forced {
        let text = format!("{} forced round start.", ctx.log_name(sender));
        ctx.server_log(
            Module::Administrative,
            &text,
            LogType::RemoteAdminActivityGameChanging,
        );
    }
    (
        forced,
        if forced {
            "Done! Forced round start."
        } else {
            "Failed to force start."
        }
        .to_owned(),
    )
}

/// `HelpCommand.GetCommandList`: visible commands with descriptions and aliases.
fn command_list(registry: &Registry, header: &str) -> String {
    let mut out = header.to_owned();
    for c in registry.all().iter().filter(|c| !c.hidden) {
        out.push('\n');
        out.push_str(c.name);
        out.push_str(" - ");
        out.push_str(c.description);
        if !c.aliases.is_empty() {
            out.push_str(" - Aliases: ");
            out.push_str(&c.aliases.join(", "));
        }
    }
    out
}

/// `HelpCommand`: the handler it runs in, or one command (following subcommands).
fn help(args: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    let registry = ctx.handlers.get(ctx.handler);
    let Some(first) = args.first() else {
        let mut list = command_list(registry, "Command list:");
        let plugin_names = crate::admin::plugin_command_names(ctx);
        if !plugin_names.is_empty() {
            list.push_str("\nPlugin commands: ");
            list.push_str(&plugin_names.join(", "));
        }
        return (true, list);
    };
    let Some(mut command) = registry.get(first).copied() else {
        if crate::admin::plugin_command_names(ctx)
            .iter()
            .any(|name| name.eq_ignore_ascii_case(first))
        {
            return (true, format!("{first} - plugin command"));
        }
        return (false, format!("Help for {first} isn't available!"));
    };
    let mut name = command.name.to_owned();
    let mut rest = &args[1..];
    while let (Some(next), Some(subs)) = (rest.first(), command.subcommands) {
        let Some(sub) = subs().get(next).copied() else {
            break;
        };
        rest = &rest[1..];
        command = sub;
        name = format!("{name} {}", sub.name);
    }
    let mut response = format!("{name} - {}", command.description);
    if !command.aliases.is_empty() {
        response.push_str("\nAliases: ");
        response.push_str(&command.aliases.join(", "));
    }
    if let Some(subs) = command.subcommands {
        response.push_str(&command_list(&subs(), "\nSubcommand list:"));
    }
    (true, response)
}

/// `PlayersCommand`.
fn players(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYER_SENSITIVE_DATA_ACCESS) {
        return (false, e);
    }
    let mut out = format!(
        "<color=cyan>List of players ({}):</color>\n",
        // `PlayersCommand` prints `AllHubs.Count - 1`: the dedicated host is excluded, dummies
        // are not, even though their own lines are skipped below.
        ctx.join_order.len() + ctx.players.dummies().len()
    );
    for &conn in ctx.join_order {
        let nickname = ctx.session.nickname(conn).unwrap_or("(no nickname)");
        let user_id = ctx.auth.user_id(conn).unwrap_or("(no UserID)");
        let id = ctx.player_id(conn).unwrap_or_default();
        out.push_str(&format!("- {nickname}: {user_id} [{id}]\n"));
    }
    (true, out)
}

/// `QueryCommand`: lists the connected query clients or disconnects them all.
fn query(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    let (success, response) = sl_console::query::query_command(ctx.query, args);
    if success
        && args
            .first()
            .is_some_and(|a| a.eq_ignore_ascii_case("kickall") || a.eq_ignore_ascii_case("ka"))
    {
        ctx.server_log(
            Module::Administrative,
            &format!("{} disconnected all query clients.", ctx.log_name(sender)),
            LogType::RemoteAdminActivityMisc,
        );
        ctx.requests.query_kick_all = true;
    }
    (success, response)
}

/// `DisconnectCommand`: only a query client (or a game client, not ported) can use it.
fn disconnect(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Sender::Query(q) = sender {
        ctx.requests.query_disconnect = Some(q.client);
        return (true, String::new());
    }
    (
        false,
        "This command can be only executed on a game client or server query client!".to_owned(),
    )
}

/// `ReloadTranslationsCommand`.
fn reload_translations(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    ctx.requests.reload_translations = true;
    (
        true,
        "Translations have been reloaded! Some elements may require full level reload.".to_owned(),
    )
}

/// `QuitCommand`. A player or query client has to confirm with `-y`.
fn quit(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if !matches!(sender, Sender::Console)
        && !args.first().is_some_and(|a| a.eq_ignore_ascii_case("-y"))
    {
        let mut response = "[WARNING] This command stops the entire server. It doesn't disconnect you from the server.\nTo confirm server shutdown add \"-y\" argument.".to_owned();
        if matches!(sender, Sender::Query(_)) {
            response += "\nTo disconnect from query use \"disconnect\" command.";
        }
        return (false, response);
    }
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    let text = format!("{} stopped the server.", ctx.log_name(sender));
    ctx.server_log(
        Module::Administrative,
        &text,
        LogType::RemoteAdminActivityGameChanging,
    );
    ctx.requests.shutdown = true;
    (true, "<size=50>GOODBYE!</size>".to_owned())
}

/// `RedirectCommand`: shut the server down and send every player to another port.
fn redirect(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    let port = match (args.len(), args.first()) {
        (1, Some(arg)) => arg.parse::<u16>().ok(),
        _ => None,
    };
    let Some(port) = port else {
        return (
            false,
            "First argument must be a valid port number.".to_owned(),
        );
    };
    let text = format!(
        "{} redirected all players to port {port}.",
        ctx.log_name(sender)
    );
    log_game_changing(ctx, &text);
    ctx.requests.idle = Some(false);
    ctx.requests.next_round = Some(NextRoundAction::Shutdown);
    ctx.requests.redirect_port = Some(port);
    ctx.requests.restart_round = true;
    (
        true,
        format!(
            "Players have been redirected to port {port}. Server will shutdown in a couple of seconds."
        ),
    )
}

/// `RidListCommand`: room names and how many of each the map has.
fn rid_list(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    let mut counts = std::collections::BTreeMap::<i32, usize>::new();
    for i in 0..ctx.session.room_count() {
        let Some(name) = ctx.session.room_name(i) else {
            continue;
        };
        if name == super::gameplay::room_name::UNNAMED {
            continue;
        }
        *counts.entry(name).or_default() += 1;
    }
    // PB2 `RidListCommand` iterates `RoomIdentifier.AllRoomIdentifiers`, which
    // `Awake` also fills with active nested prefab children.
    for name in ctx.session.nested_room_names() {
        *counts.entry(name).or_default() += 1;
    }
    if counts.is_empty() {
        return (false, "There are no rooms!".to_owned());
    }
    let mut out = String::from("--- RID List ---");
    for (name, count) in counts {
        let label = super::gameplay::room_name_label(ctx.schema, name);
        out.push_str(&format!("\n- {label} ({count})"));
    }
    (true, out)
}

/// `ReloadConfigCommand`: `ConfigFile.ReloadGameConfigs`.
fn reload_config(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONFIGS) {
        return (false, e);
    }
    let text = format!("{} reloaded configuration files.", ctx.log_name(sender));
    ctx.server_log(
        Module::Administrative,
        &text,
        LogType::RemoteAdminActivityMisc,
    );
    ctx.requests.reload_game_config = true;
    (true, "Reloaded all configs!".to_owned())
}

/// The `StopNextRound` state after this query's requests.
fn pending_next_round(ctx: &Ctx) -> NextRoundAction {
    ctx.requests.next_round.unwrap_or(ctx.info.next_round)
}

fn pending_redirect_port(ctx: &Ctx) -> u16 {
    ctx.requests.redirect_port.unwrap_or(ctx.info.redirect_port)
}

/// `NextRoundCommand`.
fn next_round(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    let port = pending_redirect_port(ctx);
    let response = match pending_next_round(ctx) {
        NextRoundAction::Restart => "Server will RESTART.".to_owned(),
        NextRoundAction::Shutdown if port != 0 => {
            format!("Server will SHUTDOWN and all players will be redirected to port {port}.")
        }
        NextRoundAction::Shutdown => "Server will SHUTDOWN.".to_owned(),
        NextRoundAction::DoNothing => "Round will normally restart.".to_owned(),
    };
    (true, response)
}

fn log_game_changing(ctx: &mut Ctx, text: &str) {
    ctx.server_log(
        Module::Administrative,
        text,
        LogType::RemoteAdminActivityGameChanging,
    );
}

/// `RestartNextRoundCommand`: toggles a restart after the round.
fn restart_next_round(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    let name = ctx.log_name(sender);
    if pending_next_round(ctx) == NextRoundAction::Restart {
        log_game_changing(
            ctx,
            &format!("{name} canceled server restart after the round end."),
        );
        ctx.requests.next_round = Some(NextRoundAction::DoNothing);
        (true, "Server WON'T restart after next round.".to_owned())
    } else {
        log_game_changing(
            ctx,
            &format!("{name} scheduled server restart after the round end."),
        );
        ctx.requests.next_round = Some(NextRoundAction::Restart);
        (true, "Server WILL restart after next round.".to_owned())
    }
}

/// `StopNextRoundCommand`: toggles a shutdown after the round, optionally redirecting the
/// players to another port.
fn stop_next_round(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    let name = ctx.log_name(sender);
    if let Some(arg) = args.first() {
        let Ok(port) = arg.parse::<u16>() else {
            return (
                false,
                "First argument, if set, must be a valid port number.".to_owned(),
            );
        };
        if port == pending_redirect_port(ctx) {
            return (
                true,
                format!("Server is already set to redirect players to port {port}."),
            );
        }
        log_game_changing(
            ctx,
            &format!("{name} set the server shutdown redirection port to {port}."),
        );
        ctx.requests.redirect_port = Some(port);
    } else if pending_redirect_port(ctx) != 0 {
        log_game_changing(
            ctx,
            &format!("{name} cleared the server shutdown redirection port."),
        );
        ctx.requests.redirect_port = Some(0);
    }
    let port = pending_redirect_port(ctx);
    if pending_next_round(ctx) == NextRoundAction::Shutdown && port == 0 {
        log_game_changing(
            ctx,
            &format!("{name} canceled server stop after the round end."),
        );
        ctx.requests.next_round = Some(NextRoundAction::DoNothing);
        (true, "Server WON'T stop after next round.".to_owned())
    } else {
        log_game_changing(
            ctx,
            &format!("{name} scheduled server stop after the round end."),
        );
        ctx.requests.next_round = Some(NextRoundAction::Shutdown);
        let redirect = if port == 0 {
            String::new()
        } else {
            format!(" and players will be redirected to port {port}")
        };
        (
            true,
            format!("Server WILL stop after next round{redirect}."),
        )
    }
}

/// `SoftRestartCommand`: restart now, players reconnect.
fn soft_restart(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    let text = format!("{} performed a soft server restart.", ctx.log_name(sender));
    log_game_changing(ctx, &text);
    ctx.requests.next_round = Some(NextRoundAction::Restart);
    ctx.requests.restart_round = true;
    (
        true,
        "Server will softly restart in a couple of seconds.".to_owned(),
    )
}

/// `UptimeRoundsCommand`.
fn uptime(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    (
        true,
        format!(
            "Server uptime: {} seconds, {} rounds.",
            crate::admin::text::format_float(ctx.info.started.elapsed().as_secs_f32()),
            ctx.info.rounds
        ),
    )
}

/// `TpsCommand`.
fn tps(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    (true, tps_text(ctx.info.tps, ctx.info.tickrate))
}

fn tps_text(current: f64, tickrate: u32) -> String {
    // Match Math.Round's midpoint rule, without changing how the server measures TPS.
    format!("TPS: {}/{tickrate}", current.round_ties_even())
}

/// `LiteNetLib4MirrorServer.Peers[id].Ping * 2`: the round trip time in whole milliseconds.
fn ping_ms(rtt: Option<f64>) -> i64 {
    // LiteNetLib's `Ping` is half the round trip.
    (rtt.unwrap_or(0.0) * 500.0).trunc() as i64 * 2
}

/// `PingCommand`: your ping, or (with `PlayersManagement`) another player's.
fn ping(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    match args.len() {
        0 => {
            let Sender::Player(conn) = sender else {
                return (
                    false,
                    "This command is only available for players!".to_owned(),
                );
            };
            if *conn == 0 {
                return (
                    false,
                    "This command is not available for the host!".to_owned(),
                );
            }
            (
                true,
                format!("Your ping: {}ms", ping_ms(ctx.server.rtt(*conn))),
            )
        }
        1 => {
            if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
                return (false, e);
            }
            let Ok(id) = args[0].parse::<i32>() else {
                return (false, "Invalid player id!".to_owned());
            };
            let Some(conn) = ctx.by_player_id(id) else {
                return (false, "Invalid player id!".to_owned());
            };
            if conn == 0 {
                return (
                    false,
                    "This command is not available for the host!".to_owned(),
                );
            }
            (true, format!("Ping: {}ms", ping_ms(ctx.server.rtt(conn))))
        }
        _ => (false, "Too many arguments! (expected 0 or 1)".to_owned()),
    }
}

/// `WikiCommand`: the client opens the page itself.
fn wiki(_: &[&str], _: &Sender, _: &mut Ctx) -> Outcome {
    (true, "Wiki page has been opened.".to_owned())
}

/// `EchoCommand`: Remote Admin users only.
fn echo(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Sender::Player(conn) = sender
        && !ctx.roles.get(*conn).is_some_and(|p| p.remote_admin)
    {
        return (
            false,
            "You don't have permissions to use this command!".to_owned(),
        );
    }
    (true, format!("Echo response: {}", args.join(" ")))
}

/// `NoopCommand`: no response.
fn noop(_: &[&str], _: &Sender, _: &mut Ctx) -> Outcome {
    (true, String::new())
}

/// `BuildInfoCommand`: separate the process from the PB1 Dedicated reference.
fn build_info(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    (
        true,
        build_info_text(
            ctx.schema.game_version.as_deref(),
            ctx.session.config.active_holiday,
        ),
    )
}

fn version(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    let game_version = ctx.schema.game_version.as_deref().unwrap_or(GAME_VERSION);
    (
        true,
        format!(
            "Server Version: {game_version} (SLRusted {})",
            env!("CARGO_PKG_VERSION")
        ),
    )
}

fn reported_ip(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if !matches!(sender, Sender::Console) {
        return (
            false,
            "Use the local server console to request the public IP.".to_owned(),
        );
    }
    ctx.requests.central_ip_lookup = true;
    (true, "Central Server IP lookup requested.".to_owned())
}

fn network_status(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    let mut connections = 0;
    let mut ready = 0;
    for conn in ctx.server.connections() {
        connections += 1;
        ready += usize::from(ctx.server.is_ready(conn));
    }
    (
        true,
        format!(
            "Headless server (no Unity client session)\nConnected peers: {connections}\nReady peers: {ready}"
        ),
    )
}

fn audio_pool_debug(_: &[&str], _: &Sender, _: &mut Ctx) -> Outcome {
    (
        true,
        "Unity audio pooling is unavailable on this headless server.".to_owned(),
    )
}

// The stock 15.0 Dedicated assembly registers both commands and toggles
// process-local static state. Its culling update body is empty; it has no
// player camera/crosshair to refresh. Never forward these toggles to clients.
static ACCURACY_STATS_ENABLED: AtomicBool = AtomicBool::new(false);
static CULLING_PAUSE_REQUESTED: AtomicBool = AtomicBool::new(false);

fn toggle_accuracy_stats(state: &AtomicBool) -> Outcome {
    let enabled = !state.fetch_xor(true, Ordering::Relaxed);
    let status = if enabled { "Enabled" } else { "Disabled" };
    (
        true,
        format!(
            "Accuracy stats crosshair status: {status}\nIf changes aren't applied automatically, re-equip your firearm."
        ),
    )
}

fn toggle_culling_pause(state: &AtomicBool) -> Outcome {
    let paused = !state.fetch_xor(true, Ordering::Relaxed);
    let response = if paused {
        "Culling system paused successfully. It may become unpaused when playing on a server with active enemies."
    } else {
        "Culling system unpaused or failed to pause. This feature is unavailable when playing on a server with active enemies."
    };
    (true, response.to_owned())
}

fn accuracy_stats(_: &[&str], _: &Sender, _: &mut Ctx) -> Outcome {
    toggle_accuracy_stats(&ACCURACY_STATS_ENABLED)
}

fn pause_culling(_: &[&str], _: &Sender, _: &mut Ctx) -> Outcome {
    toggle_culling_pause(&CULLING_PAUSE_REQUESTED)
}

fn build_info_text(data_version: Option<&str>, active_holiday: i32) -> String {
    use crate::seasonal::holiday;

    let holiday = match active_holiday {
        holiday::NONE => "None",
        holiday::CHRISTMAS => "Christmas",
        holiday::HALLOWEEN => "Halloween",
        holiday::APRIL_FOOLS => "AprilFools",
        _ => "Unknown",
    };
    let loaded = data_version
        .filter(|version| !version.trim().is_empty())
        .unwrap_or("Unknown");
    format!(
        "Build info:\n\
         Game version: {GAME_VERSION}\n\
         Loaded data version: {loaded}\n\
         Preauth version: {GAME_VERSION}\n\
         SLRusted version: {}\n\
         Holiday type: {holiday}\n\
         Headless: True\n\
         Modded: True\n\
         Build GUID: (none, SLRusted)\n\
         Unity version: Not applicable (Rust server)\n\n\
         Dedicated reference version: 15.0.0-public-beta-1-0b66881b\n\
         Reference build type: PublicBeta\n\
         Reference build timestamp: 2026-12-13 23:31:04Z\n\
         Reference public beta: True",
        env!("CARGO_PKG_VERSION")
    )
}

/// `ContactCommand`.
fn contact(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Sender::Player(conn) = sender
        && !ctx.roles.get(*conn).is_some_and(|p| p.remote_admin)
    {
        return (
            false,
            "You don't have permissions to execute this command.".to_owned(),
        );
    }
    (
        true,
        format!("Contact email address: {}", ctx.info.contact_email),
    )
}

/// `BufferSizeCommand`: `ServerStatic.ServerOutput` is a `StandardOutput` unless the game was
/// started with `-console`. SLRusted always uses the console output, so the C# non-TcpConsole
/// branch is the faithful result.
fn buffer_size(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    (false, "Current ServerOutput is not TcpConsole!".to_owned())
}

/// `HttpInfoCommand`: report the configured outbound HTTP stack, not a live probe.
fn http_info(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    (true, http_info_text(ctx.info))
}

fn http_info_text(info: &ServerInfo) -> String {
    let enabled = |value| if value { "enabled" } else { "disabled" };
    // These are the transport and default TLS backend used by sl-auth. No
    // request is made here, and these fields don't attest remote availability.
    format!(
        "HTTP client: ureq (outbound Central Server)\nEncryption: rustls with WebPKI roots for HTTPS\nWeak security override: unavailable\nKey refresh at startup: {}\nPublic listing at startup: {}",
        enabled(info.central_http_key_refresh),
        enabled(info.central_http_listing),
    )
}

/// `IdCommand`: `ReferenceHub.LocalHub.PlayerId`. The dedicated server has no local hub; a
/// player's own `.id` is dispatched with that player as the sender.
fn id_response(player_id: Option<i32>) -> Outcome {
    match player_id {
        Some(id) => (true, format!("Your Player ID on the current server: {id}")),
        None => (
            false,
            "You must join a server to execute this command.".to_owned(),
        ),
    }
}

fn id_command(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    id_response(match sender {
        Sender::Player(conn) => ctx.players.get(*conn).map(|p| p.player_id),
        _ => None,
    })
}

/// `PrrCommand`: the TcpConsole debug flood command. `ServerConsole.AddLog` writes to the
/// server output, which is the console log in SLRusted.
fn prr_command(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    if args.is_empty() {
        return (false, "Syntax error: prr <long/flood>".to_owned());
    }
    ctx.server_log(
        Module::Administrative,
        &format!(
            "{} used LocalAdmin debug flood command.",
            ctx.log_name(sender)
        ),
        LogType::RemoteAdminActivityMisc,
    );
    match args[0].to_ascii_lowercase().as_str() {
        "flood" => {
            let Some(amount) = args.get(1).and_then(|a| a.trim().parse::<u32>().ok()) else {
                return (
                    false,
                    "Syntax error: prr flood <amount of messages>".to_owned(),
                );
            };
            for i in 0..amount {
                ctx.log(format!("Flood message #{i}."));
            }
            (true, "Printed".to_owned())
        }
        "long" => {
            let Some(length) = args.get(1).and_then(|a| a.trim().parse::<u64>().ok()) else {
                return (false, "Syntax error: prr long <length>".to_owned());
            };
            let lines = length / 10_000;
            if lines == 0 {
                return (false, "Syntax error: too small length".to_owned());
            }
            // The C# appends one literal of exactly 10,000 'a' characters per line.
            ctx.log("a".repeat((lines * 10_000) as usize));
            (true, "Printed".to_owned())
        }
        _ => (false, "Syntax error: prr <long/flood>".to_owned()),
    }
}

/// `RconCommand`: the line goes through the server console's command handler as `sender`.
fn remote_console(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    if args.is_empty() {
        let usage = ctx
            .handlers
            .remote_admin
            .get(&ctx.invoked_as)
            .map(CommandDef::display_usage)
            .unwrap_or_else(|| "[Command] ".to_owned());
        return (
            false,
            format!(
                "To execute this command provide at least 1 argument!\nUsage: {} {}",
                ctx.invoked_as, usage
            ),
        );
    }
    let allow_central = ctx.data.permissions.config().get_bool(
        "allow_central_server_commands_as_ServerConsoleCommands",
        false,
    );
    if args[0].starts_with('!') && !allow_central {
        return (
            false,
            "Running central server commands in Remote Admin is disabled in RA config file!"
                .to_owned(),
        );
    }
    // `RAUtils.FormatArguments(arguments, 0)`: every argument, including the last, is
    // followed by a space. The log and the response quote this exact text.
    let text = format_arguments(args, 0);
    let log = format!(
        "{} executed command as server console: {text}.",
        ctx.log_name(sender)
    );
    ctx.server_log(
        Module::Administrative,
        &log,
        LogType::RemoteAdminActivityGameChanging,
    );
    crate::admin::console_command_as(ctx, &text, sender);
    (
        true,
        format!("Command \"{text}\" executed in server console!"),
    )
}

/// `ExternalLookupCommand`: the hidden Remote Admin lookup used by the panel. The config
/// controls whether the panel asks for a URL-only hint or a full external authentication.
fn external_lookup(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    let any_permission = [
        perm::BANNING_UP_TO_DAY,
        perm::LONG_TERM_BANNING,
        perm::SET_GROUP,
        perm::PLAYERS_MANAGEMENT,
        perm::PERMISSIONS_MANAGEMENT,
        perm::VIEW_HIDDEN_BADGES,
        perm::PLAYER_SENSITIVE_DATA_ACCESS,
        perm::VIEW_HIDDEN_GLOBAL_BADGES,
    ];
    if let Err(e) = ctx.check_any_permission(sender, &any_permission) {
        return (false, e);
    }
    let Sender::Player(_) = sender else {
        return (
            false,
            "This command can only be executed by players!".to_owned(),
        );
    };
    let text = if let Some(argument) = args.first() {
        let Some(id) = argument.trim().parse::<i32>().ok() else {
            return (false, "Invalid player id!".to_owned());
        };
        let Some(conn) = ctx
            .players
            .connections()
            .into_iter()
            .find(|c| ctx.players.get(*c).is_some_and(|p| p.player_id == id))
        else {
            return (false, "Invalid player id!".to_owned());
        };
        ctx.auth.user_id(conn).unwrap_or_default().to_owned()
    } else {
        String::new()
    };

    let (mode, url) = {
        let config = ctx.data.permissions.config();
        (
            config
                .get_string("external_player_lookup_mode", "disabled")
                .trim()
                .to_ascii_lowercase(),
            config
                .get_string("external_player_lookup_url", "")
                .to_owned(),
        )
    };
    match mode.as_str() {
        "urlonly" => {
            let hint = format!("%{text}%{url}");
            // `PlayerCommandSender.RaReply` sends this as a separate response; the command
            // response itself is only "Lookup success!".
            ctx.reply(sender, &hint, true, false, "");
            (true, "Lookup success!".to_owned())
        }
        "fullauth" => {
            // The HTTP coroutine to the configured external server cannot be driven by the
            // Rust server loop, so only the accepted response is reproduced.
            (
                true,
                "Initiated communication with external server.".to_owned(),
            )
        }
        _ => (
            false,
            "Invalid mode or command disabled via config.".to_owned(),
        ),
    }
}

/// `RAConfigCommand`: `setconfig`, gated on `ServerConfigs`. The values the original keeps
/// in statics (`ServerConsole.FriendlyFire`, `PlayerList.Title`, `SpawnProtected.*`,
/// `PocketDimensionTeleport.RefreshExit`) live in the session's config here.
fn set_config(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONFIGS) {
        return (false, e);
    }
    if args.len() < 2 {
        return (
            false,
            "To execute this command provide at least 2 arguments!".to_owned(),
        );
    }
    let option = args[0];
    let value = args[1..].join(" ").trim().to_owned();
    // `ServerLogs.AddLog`: written before the value is validated, like the original.
    let text = format!(
        "{} changed server configuration: {option}: {value}.",
        ctx.log_name(sender),
    );
    ctx.server_log(
        Module::Administrative,
        &text,
        LogType::RemoteAdminActivityGameChanging,
    );
    // `bool.TryParse`, then the `toggle` spelling the original accepts for three keys.
    let parse_or_toggle = |current: bool| -> Option<bool> {
        parse_bool(&value).or_else(|| value.eq_ignore_ascii_case("toggle").then_some(!current))
    };
    let done = |state: bool| {
        format!(
            "Done! Config [{option}] has been set to [{}]!",
            yes_no(state)
        )
    };
    match option.to_uppercase().as_str() {
        "FRIENDLY_FIRE" => {
            let Some(state) = parse_or_toggle(ctx.session.config.friendly_fire) else {
                return (
                    false,
                    format!("{option} has invalid value, {value} is not a valid bool!"),
                );
            };
            ctx.session.config.friendly_fire = state;
            ctx.session.refresh_server_config(ctx.world);
            (true, done(state))
        }
        "PLAYER_LIST_TITLE" => {
            // `NameFormatter.ProcessExpression` interpolation is not ported: the text is the
            // title verbatim.
            ctx.session.config.player_list_title = value.clone();
            ctx.session.refresh_server_config(ctx.world);
            (
                true,
                format!(
                    "Done! Config [{option}] has been set to [{}]!",
                    ctx.session.config.player_list_title
                ),
            )
        }
        "PD_REFRESH_EXIT" => {
            let Some(state) = parse_bool(&value) else {
                return (
                    false,
                    format!("{option} has invalid value, {value} is not a valid bool!"),
                );
            };
            ctx.session.set_pocket_dimension_refresh_exit(state);
            (true, done(state))
        }
        "SPAWN_PROTECT_ENABLED" => {
            let Some(state) = parse_or_toggle(ctx.session.config.spawn_protect.enabled) else {
                return (
                    false,
                    format!("{option} has invalid value, {value} is not a valid bool!"),
                );
            };
            ctx.session.config.spawn_protect.enabled = state;
            (true, done(state))
        }
        "SPAWN_PROTECT_TIME" => {
            let Ok(time) = value.parse::<i32>() else {
                return (
                    false,
                    format!("{option} has invalid value, {value} is not a valid integer!"),
                );
            };
            ctx.session.config.spawn_protect.duration = time as f32;
            (
                true,
                format!("Done! Config [{option}] has been set to [{time}]!"),
            )
        }
        _ => (false, format!("Invalid config {option}")),
    }
}

fn yes_no(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}

/// `Shared.SrvCfgCommand` (and `Console.SrvCfgCommand`, which runs `.srvcfg` locally): the
/// extended view for the console and for players with `ServerConsoleCommands` or
/// `ServerConfigs`.
fn srvcfg(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    let info = ctx.info;
    let extended = match sender {
        Sender::Console => true,
        Sender::Player(_) | Sender::Query(_) => PermissionsHandler::is_permitted(
            ctx.permissions(sender),
            perm::SERVER_CONSOLE_COMMANDS | perm::SERVER_CONFIGS,
        ),
    };
    let password = yes_no(ctx.data.permissions.override_enabled());
    let friendly_fire = yes_no(ctx.session.config.friendly_fire);
    let online = yes_no(info.online);
    let whitelist = yes_no(info.whitelist);
    let query_status = format!(
        "{} with port shift {}",
        yes_no(info.query_enabled),
        info.query_port_shift
    );
    let mut out = String::new();
    if extended {
        out.push_str("Extended server configuration:\n");
        out.push_str(&format!("Server name: {}\n", info.server_name));
        out.push_str(&format!("Server IP: {}\n", info.ip));
        out.push_str(&format!("Current Server IP: {}\n", info.ip));
        out.push_str(&format!("Server port: {}\n", info.port));
        out.push_str("Server pastebin ID: \n");
        out.push_str(&format!("Server max players: {}\n", info.max_players));
        out.push_str(&format!("Online mode: {online}\n"));
        out.push_str(&format!("RA password authentication: {password}\n"));
        out.push_str("IP banning: True\n");
        out.push_str(&format!("Whitelist: {whitelist}\n"));
        out.push_str(&format!("Query status: {query_status}\n"));
        out.push_str(&format!("Friendly fire: {friendly_fire}\n"));
        out.push_str(&format!("Map seed: {}\n", info.config_seed));
    } else {
        out.push_str("Basic server configuration:\n");
        out.push_str(&format!("Server name: {}\n", info.server_name));
        out.push_str("Server pastebin ID: \n");
        out.push_str(&format!("Server max players: {}\n", info.max_players));
        out.push_str(&format!("RA password authentication: {password}\n"));
        out.push_str(&format!("Online mode: {online}\n"));
        out.push_str(&format!("Whitelist: {whitelist}\n"));
        out.push_str(&format!("Friendly fire: {friendly_fire}\n"));
    }
    (true, out)
}

fn config_subcommands() -> Registry {
    Registry::of([
        CommandDef::new("reload", "Reloads the games config", config_reload).aliases(&["r", "rld"]),
        CommandDef::new("open", "Opens the games config", config_open).aliases(&["o", "op"]),
        CommandDef::new("path", "Returns the path to the config file", config_path),
        CommandDef::new(
            "value",
            "Returns the value of specified config key",
            config_value,
        )
        .aliases(&["val"])
        .usage(&["Key"]),
    ])
}

/// `OpenCommand`: the game opens `config_gameplay.txt` with `Application.OpenURL`, which has
/// no server-side equivalent. The console checks and response are reproduced.
fn config_open(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if !matches!(sender, Sender::Console) {
        return (
            false,
            "This command can only be executed from the server or client console.".to_owned(),
        );
    }
    if !ctx.server.is_active() {
        return (
            false,
            "This command can only be used on a server.".to_owned(),
        );
    }
    let Some(paths) = ctx.data.paths.as_ref() else {
        return (false, "Config file not found!".to_owned());
    };
    if !paths.config.join("config_gameplay.txt").is_file() {
        return (false, "Config file not found!".to_owned());
    }
    // `Application.OpenURL` would open the file in the OS text editor; a dedicated server has
    // no such UI. The console response is the game's.
    (true, "Config file opened.".to_owned())
}

/// `PathCommand`: `FileManager.GetAppFolder(true, true)`, including the trailing separator.
fn config_path(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONFIGS) {
        return (false, e);
    }
    let path = ctx
        .data
        .paths
        .as_ref()
        .map(sl_admin::AdminPaths::config_display)
        .unwrap_or_default();
    (true, format!("Configuration file path: <i>{path}</i>"))
}

/// `ValueCommand`: a raw `ConfigFile.ServerConfig.TryGetString` key. Values set only through
/// `slrusted.toml` or the command line are not present there, exactly as on the vanilla server.
fn config_value(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONFIGS) {
        return (false, e);
    }
    let Some(key) = args.first() else {
        return (false, "Please specify the config key!".to_owned());
    };
    if key.eq_ignore_ascii_case("query_administrator_password")
        || key.eq_ignore_ascii_case("administrator_query_password")
    {
        return (
            false,
            "You can't read value of this config key for security reasons.".to_owned(),
        );
    }
    match ctx
        .info
        .gameplay_config
        .as_ref()
        .and_then(|c| c.try_get_string(key))
    {
        Some(value) => (true, format!("The value of <i>'{key}'</i> is: {value}")),
        None => (
            false,
            format!("Key <i>'{key}'</i> is not present in the config!"),
        ),
    }
}

/// `ConfigCommand`.
fn config(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    config_subcommands().execute_parent(args, sender, ctx, |_, _, _| {
        (
            false,
            "Please specify a valid subcommand! The valid commands are: Reload/Path/Value/Open."
                .to_owned(),
        )
    })
}

/// `ConfigCommand.ReloadCommand`: the Remote Admin config, the lists and the gameplay
/// config (`ConfigFile.ReloadGameConfigs`).
fn config_reload(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONFIGS) {
        return (false, e);
    }
    let text = format!(
        "{} reloaded configuration and permissions files.",
        ctx.log_name(sender)
    );
    ctx.server_log(
        Module::Administrative,
        &text,
        LogType::RemoteAdminActivityMisc,
    );
    ctx.requests.reload_admin_data = true;
    ctx.requests.reload_game_config = true;
    (
        true,
        "Configuration file successfully reloaded. Some of the changes will be applied in the next round.".to_owned(),
    )
}

/// `RefreshCommandsCommand`: the command lists are built in, so there is nothing to reload.
fn refresh_commands(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    (true, "Successfully reloaded all commands!".to_owned())
}

/// `PermCommand`.
fn perm_command(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    let required = match sender {
        Sender::Player(conn) => ctx
            .roles
            .get(*conn)
            .and_then(|p| p.group.as_ref())
            .map_or("0".to_owned(), |g| g.required_kick_power.to_string()),
        Sender::Console | Sender::Query(_) => "N/A".to_owned(),
    };
    let permissions = ctx.permissions(sender);
    let handler = &ctx.data.permissions;
    let mut out = format!(
        "Your kick power: {}\nKick power required to kick you: {required}\nYour permissions:",
        ctx.kick_power(sender)
    );
    for (name, value) in handler.permissions() {
        let star = if handler.is_ra_permitted(*value) {
            "*"
        } else {
            ""
        };
        let yes = if handler.is_permitted_name(permissions, name) {
            "YES"
        } else {
            "NO"
        };
        out.push_str(&format!("\n{name}{star} ({value}): {yes}"));
    }
    (true, out)
}

/// `GroupsCommand`.
pub(super) fn groups(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(_e) = ctx.check_permission(sender, perm::PERMISSIONS_MANAGEMENT) {
        return (
            false,
            "You don't have permissions to execute this command.".to_owned(),
        );
    }
    let mut out = "Groups defined on this server:".to_owned();
    for group in ctx.data.permissions.groups() {
        match ctx.roles.named_color(&group.badge_color) {
            Some(color) => out.push_str(&format!(
                "\n{} ({}) - <color=#{}>{}</color> in color {}",
                group.name, group.permissions, color.color_hex, group.badge_text, group.badge_color
            )),
            None => out.push_str(&format!(
                "\n{} ({}) - <color=#>{}</color> in color {}",
                group.name, group.permissions, group.badge_text, group.badge_color
            )),
        }
        for (value, code) in PERMISSION_CODES {
            if PermissionsHandler::is_permitted(group.permissions, value) {
                out.push_str(&format!(
                    "<color={}> {code}</color>",
                    permission_type_color(permission_type(value))
                ));
            }
        }
    }
    (true, out)
}

/// `HideTagCommand`.
fn hide_tag(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    let Sender::Player(conn) = *sender else {
        return (false, "You must be in-game to use this command!".to_owned());
    };
    if ctx
        .roles
        .get(conn)
        .is_some_and(|p| p.hidden_badge.as_deref().is_some_and(|b| !b.is_empty()))
    {
        return (false, "Your badge is already hidden.".to_owned());
    }
    if !roles::try_hide_tag(ctx, conn) {
        return (false, "Your don't have any badge.".to_owned());
    }
    (true, "Tag hidden.".to_owned())
}

/// `ShowTagCommand`.
fn show_tag(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    let Sender::Player(conn) = *sender else {
        return (false, "You must be in-game to use this command!".to_owned());
    };
    roles::refresh_local_tag(ctx, conn);
    (true, "Local tag refreshed.".to_owned())
}

/// `GlobalTagCommand`: global badges come from the Central Server badge token, which is not
/// ported, so nobody has one.
fn global_tag(_: &[&str], sender: &Sender, _: &mut Ctx) -> Outcome {
    if !matches!(sender, Sender::Player(_)) {
        return (false, "You must be in-game to use this command!".to_owned());
    }
    (false, "You don't have a global tag.".to_owned())
}

/// `SeedCommand`.
fn seed(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    (true, format!("Map seed is: {}", ctx.info.seed))
}

/// `ItemListCommand`: the effective loaded template keys, not all known categories.
fn item_list(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    let mut out = "<size=25>Item List:</size>\n".to_owned();
    let types = ctx
        .session
        .inventories()
        .map(|i| i.listed_item_types())
        .unwrap_or_default();
    for t in types {
        let name = ctx
            .schema
            .enum_name("ItemType", i64::from(t))
            .unwrap_or("?");
        out.push_str(&format!("ITEM#{t:03} : {name}\n"));
    }
    (true, out)
}

/// `RoleListCommand`: list the PB1 role catalog and use the local Class_Names
/// translations that supply `PlayerRoleBase.RoleName` in the Dedicated reference.
fn role_list(_: &[&str], _: &Sender, ctx: &mut Ctx) -> Outcome {
    let translations = ctx.info.translations.as_deref();
    (
        true,
        role_list_text(|id, fallback| {
            translations.map_or_else(
                || fallback.to_owned(),
                |t| t.get("Class_Names", id, fallback),
            )
        }),
    )
}

fn role_list_text(mut localize: impl FnMut(usize, &str) -> String) -> String {
    let mut out = "<size=25>List of role:</size>\n".to_owned();
    // The Rust catalog is in stable ID order. CustomRole has no PB1 prefab;
    // DestroyedRole is hidden. ChaosCar obfuscates its network role, not this list.
    let roles = (0..=role::DRIVABLE_CHAOS_CAR)
        .filter(|r| !matches!(*r, role::CUSTOM_ROLE | role::DESTROYED));
    for r in roles {
        let name = role_name(r);
        let display = if r == role::FILMMAKER {
            role_display_name(r).to_owned()
        } else {
            localize(r as usize, name)
        };
        out.push_str(&format!("Role #{r:03} : {name} - \"{display}\"\n"));
    }
    out
}

/// `IdleCommand`.
fn idle(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    let active = ctx.requests.idle.unwrap_or(ctx.info.idle);
    let Some(arg) = args.first() else {
        let not = if active { "" } else { "**NOT** " };
        return (true, format!("Server is {not}currently in idle mode."));
    };
    let console = matches!(sender, Sender::Console);
    let name = ctx.log_name(sender);
    let (state, log, response) = match arg.to_uppercase().as_str() {
        "E" | "-E" | "ENABLE" => {
            if active {
                return (false, "Server is already in the idle mode.".to_owned());
            }
            if !ctx.join_order.is_empty() {
                return (
                    false,
                    "You can't enable the idle mode when players are connected to the server."
                        .to_owned(),
                );
            }
            (true, "enabled the idle mode.", "Idle mode enabled.")
        }
        "F" | "-F" | "FORCE" => {
            if active {
                return (false, "Server is already in the idle mode.".to_owned());
            }
            (
                true,
                "force enabled the idle mode.",
                "Idle mode force enabled.",
            )
        }
        "D" | "-D" | "DISABLE" => {
            if !active {
                return (false, "Server isn't in idle mode.".to_owned());
            }
            (false, "disabled the idle mode.", "Idle mode disabled")
        }
        _ => {
            return (
                false,
                "Unknown subcommand.\nUsage: idle [Enable/Disable/ForceEnable (Optional)] ."
                    .to_owned(),
            );
        }
    };
    ctx.requests.idle = Some(state);
    if console {
        return (true, String::new());
    }
    log_game_changing(ctx, &format!("{name} {log}"));
    (true, response.to_owned())
}

/// `ArgsCommand`.
fn args(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    let mut out = "Startup args:\n".to_owned();
    for a in &ctx.info.args {
        out.push_str(&format!("- {a}\n"));
    }
    (true, out)
}

/// `LennyCommand`.
fn lenny(_: &[&str], _: &Sender, _: &mut Ctx) -> Outcome {
    (
        true,
        "<size=200>( \u{0361}° \u{035c}ʖ \u{0361}°)</size>".to_owned(),
    )
}

/// SLRusted's `givecard <player id> <ItemType> <settings.json>`: a customizable keycard with
/// the options in the file (`keycards::CardOptions`).
fn give_card(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::GIVING_ITEMS) {
        return (false, e);
    }
    let [player, item, settings] = args[..] else {
        return (
            false,
            "Usage: givecard <player id> <ItemType> <settings.json>".to_owned(),
        );
    };
    let Some(conn) = player
        .parse::<i32>()
        .ok()
        .and_then(|id| ctx.by_player_id(id))
    else {
        return (false, format!("No player with id {player}."));
    };
    let Some(item_type) = ctx.schema.enum_value("ItemType", item) else {
        return (false, format!("Unknown item {item}."));
    };
    let options = match std::fs::read_to_string(settings)
        .map_err(|e| e.to_string())
        .and_then(|t| {
            serde_json::from_str::<crate::keycards::CardOptions>(&t).map_err(|e| e.to_string())
        }) {
        Ok(o) => o,
        Err(e) => return (false, format!("{settings}: {e}")),
    };
    let (players, world, server, now) = (&*ctx.players, &mut *ctx.world, &mut *ctx.server, ctx.now);
    let Some(inv) = ctx.session.inventories_mut() else {
        return (false, "Inventories are not loaded.".to_owned());
    };
    match inv.give_card(
        conn,
        item_type as i32,
        &options,
        players,
        world,
        server,
        now,
    ) {
        Ok(serial) => (true, format!("Custom card given (serial {serial}).")),
        Err(e) => (false, format!("givecard: {e}")),
    }
}

/// SLRusted's `tp <player id> <x> <y> <z>`: moves a living player to a world position.
fn teleport(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::PLAYERS_MANAGEMENT) {
        return (false, e);
    }
    let [player, x, y, z] = args[..] else {
        return (false, "Usage: tp <player id> <x> <y> <z>".to_owned());
    };
    let Some(conn) = player
        .parse::<i32>()
        .ok()
        .and_then(|id| ctx.by_player_id(id))
    else {
        return (false, format!("No player with id {player}."));
    };
    let [Some(x), Some(y), Some(z)] =
        [x, y, z].map(|v| v.parse::<f32>().ok().filter(|v| v.is_finite()))
    else {
        return (false, "Usage: tp <player id> <x> <y> <z>".to_owned());
    };
    if !ctx.session.teleport(conn, [x, y, z], ctx.server, ctx.now) {
        return (false, format!("Player {player} is not alive."));
    }
    let text = format!(
        "{} teleported player {} to {x} {y} {z}.",
        ctx.log_name(sender),
        ctx.logged_name(conn)
    );
    ctx.server_log(
        Module::Administrative,
        &text,
        LogType::RemoteAdminActivityGameChanging,
    );
    (true, format!("Teleported player {player} to {x} {y} {z}."))
}

/// SLRusted's `decontime <seconds>`: `DecontaminationController.TimeOffset`.
fn decontamination_time(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ROUND_EVENTS) {
        return (false, e);
    }
    let Some(value) = args
        .first()
        .filter(|_| args.len() == 1)
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|v| v.is_finite())
    else {
        return (false, "Usage: decontime <finite offset seconds>".to_owned());
    };
    if !ctx
        .session
        .set_decontamination_time_offset(value, ctx.world, ctx.now)
    {
        return (false, "LCZ decontamination is not available.".to_owned());
    }
    let text = format!(
        "{} set the LCZ decontamination time offset to {value} seconds.",
        ctx.log_name(sender)
    );
    ctx.server_log(
        Module::Administrative,
        &text,
        LogType::RemoteAdminActivityGameChanging,
    );
    (true, format!("LCZ time offset set to {value} seconds."))
}

/// SLRusted's `role_trace` diagnostic: records role changes locally, without tokens, IPs or
/// Steam ids. `show` prints the last 50 matching events; filtering is by source, reason or role.
fn role_trace(args: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::SERVER_CONSOLE_COMMANDS) {
        return (false, e);
    }
    let action = args.first().copied().unwrap_or("show");
    let filter = args.get(1).copied().unwrap_or("");
    if args.len() > 2 || !matches!(action, "on" | "off" | "clear" | "show" | "candidates") {
        return (
            false,
            "Usage: role_trace on|off|clear|show [filter]|candidates".to_owned(),
        );
    }
    match action {
        "on" => {
            ctx.session.set_role_trace(true);
            (true, "role_trace enabled".to_owned())
        }
        "off" => {
            ctx.session.set_role_trace(false);
            (true, "role_trace disabled; events cleared".to_owned())
        }
        "clear" => {
            ctx.session.clear_role_trace();
            (true, "role_trace events cleared".to_owned())
        }
        "candidates" => {
            // `WaveSpawner.GetSpawnablePlayers` only considers ready spectators. Show the live
            // players too, so a QA operator can tell a rejected living role from a missing
            // client handshake.
            let mut text =
                "role_trace candidates (ready spectators are wave candidates):\n".to_owned();
            for &conn in ctx.join_order {
                let Some(state) = ctx.session.role(conn) else {
                    continue;
                };
                let id = crate::role_trace::LocalId {
                    net_id: ctx.players.get(conn).map(|h| h.net_id),
                    player_id: ctx.players.get(conn).map(|h| h.player_id),
                    conn,
                };
                let ready = ctx.server.is_ready(conn);
                let eligible = state.role == role::SPECTATOR && ready;
                text.push_str(&format!(
                    "{} {} ready={} {} ({})\n",
                    id.format(),
                    role_name(state.role),
                    ready,
                    if eligible { "candidate" } else { "rejected" },
                    if state.role == role::SPECTATOR {
                        "spectator"
                    } else {
                        "living role"
                    },
                ));
            }
            (true, text)
        }
        _ => {
            let lines = ctx.session.role_trace_lines(filter);
            let mut text = crate::role_trace::report(&lines, 50);
            let discarded = ctx.session.role_trace_discarded();
            if discarded != 0 {
                text.push_str(&format!("role_trace: {discarded} older event(s) evicted\n"));
            }
            (true, text)
        }
    }
}

/// `Console.RoundRestartCommand`.
fn round_restart(_: &[&str], sender: &Sender, ctx: &mut Ctx) -> Outcome {
    if let Err(e) = ctx.check_permission(sender, perm::ROUND_EVENTS) {
        return (false, e);
    }
    let text = format!("{} forced round restart.", ctx.log_name(sender));
    log_game_changing(ctx, &text);
    ctx.requests.restart_round = true;
    (true, "Round restart forced.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pb2_dedicated_render_console_toggles_and_aliases() {
        let handlers = crate::admin::Handlers::new();
        for token in [
            "accuracystats",
            "accstats",
            "inaccstats",
            "inaccuracystats",
            "statsacc",
            "statsinacc",
        ] {
            assert_eq!(
                handlers.game_console.get(token).unwrap().name,
                "accuracystats"
            );
            assert!(handlers.remote_admin.get(token).is_none());
            assert!(handlers.client.get(token).is_none());
        }
        for token in ["pauseculling", "cullingpause"] {
            assert_eq!(
                handlers.game_console.get(token).unwrap().name,
                "pauseculling"
            );
            assert!(handlers.remote_admin.get(token).is_none());
            assert!(handlers.client.get(token).is_none());
        }
        let accuracy = AtomicBool::new(false);
        let culling = AtomicBool::new(false);
        let (success, response) = toggle_accuracy_stats(&accuracy);
        assert!(success && response.contains("Enabled"));
        assert!(!culling.load(Ordering::Relaxed));
        let (success, response) = toggle_accuracy_stats(&accuracy);
        assert!(success && response.contains("Disabled"));
        let (success, response) = toggle_culling_pause(&culling);
        assert!(success && response.starts_with("Culling system paused successfully."));
        assert!(!accuracy.load(Ordering::Relaxed));
        let (success, response) = toggle_culling_pause(&culling);
        assert!(success && response.starts_with("Culling system unpaused"));
        assert!(!culling.load(Ordering::Relaxed));
    }

    #[test]
    fn pb2_ridlist_reports_nested_duplicate_unnamed_and_rebuilt_rosters() {
        use crate::admin::{HandlerKind, Handlers, Requests, ServerRoles, console_command_as};
        use crate::auth::{AuthSettings, Authentication};
        use crate::doors::Doors;
        use crate::players::Players;
        use crate::session::{Session, SessionConfig};
        use crate::spawnpoints::RoleSpawnpoints;
        use crate::waypoints::Waypoints;
        use crate::zones::Rooms;
        use sl_mapgen::{Facility, MapGenData, SpawnedRoom};
        use sl_net::world::World;
        use sl_net::{MirrorServer, ServerConfig};
        use std::sync::Arc;

        // Isolated ordinary enum-only fixture, not a startup schema, no game fixtures.
        let schema: Arc<sl_proto::Schema> = Arc::new(
            serde_json::from_value(serde_json::json!({
                "messages": [], "behaviours": [], "writers": {}, "generated_writers": {},
                "enums": [{
                    "name": "MapGeneration.RoomName",
                    "values": [
                        {"name": "Unnamed", "value": 0},
                        {"name": "SyntheticParent", "value": 700},
                        {"name": "SyntheticNested", "value": 701}
                    ]
                }]
            }))
            .unwrap(),
        );
        let parent_template = serde_json::json!({
            "prefab": "ridlist_parent",
            "name": 700,
            "shape": 0,
            "zone": 0,
            "min_amount": 0,
            "max_amount": 0,
            "chance_multiplier": 1.0,
            "adjacent_chance_multiplier": 1.0,
            "first_chance_multiplier": 1.0,
            "special_room": false,
            "holiday_variants": [],
            "identities": [],
            "connector_spawnpoints": [],
            "structure_spawnpoints": [],
            "door_nametags": [],
            "item_spawnpoints": [],
            "lockers": [],
            "hazard_spawnpoints": [],
            "nested_rooms": [
                {"prefab": "nested_parent", "name": 700, "zone": 0, "shape": 0,
                 "local_position": [0.0, 0.0, 0.0], "local_rotation": [0.0, 0.0, 0.0, 1.0]},
                {"prefab": "nested_first", "name": 701, "zone": 0, "shape": 0,
                 "local_position": [15.0, 0.0, 0.0], "local_rotation": [0.0, 0.0, 0.0, 1.0]},
                {"prefab": "nested_second", "name": 701, "zone": 0, "shape": 0,
                 "local_position": [30.0, 0.0, 0.0], "local_rotation": [0.0, 0.0, 0.0, 1.0]},
                {"prefab": "nested_unnamed", "name": 0, "zone": 0, "shape": 0,
                 "local_position": [45.0, 0.0, 0.0], "local_rotation": [0.0, 0.0, 0.0, 1.0]},
                {"prefab": "nested_unknown", "name": 702, "zone": 0, "shape": 0,
                 "local_position": [60.0, 0.0, 0.0], "local_rotation": [0.0, 0.0, 0.0, 1.0]}
            ]
        });
        let mut unnamed_template = parent_template.clone();
        unnamed_template["prefab"] = serde_json::json!("ridlist_unnamed");
        unnamed_template["name"] = serde_json::json!(0);
        unnamed_template["nested_rooms"] = serde_json::json!([]);
        let mapgen: MapGenData = serde_json::from_value(serde_json::json!({
            "pair_definitions": [],
            "generators": [],
            "rooms": {
                "ridlist_parent": parent_template,
                "ridlist_unnamed": unnamed_template
            },
            "connectors": [],
            "structures": {"spawner_delay": 0.0, "unfreeze_delay": 0.0, "templates": []},
            "item_scenarios": {}
        }))
        .unwrap();
        let physical = |prefab: &str, name: i32, x: f32| SpawnedRoom {
            room: prefab.into(),
            prefab: prefab.into(),
            name,
            shape: 0,
            zone: 0,
            position: [x, 0.0, 0.0],
            rotation: [0.0, 0.0, 0.0, 1.0],
            world_bounds: None,
            cullable: false,
            not_aligned_with_grid: false,
            additional_preculling_points: Vec::new(),
            duplicate_id: 0,
            coords: None,
            identities: Vec::new(),
        };
        let facility = Facility {
            rooms: vec![
                physical("ridlist_parent", 700, 0.0),
                physical("ridlist_unnamed", 0, 90.0),
            ],
            ..Default::default()
        };
        let mut session = Session::new(
            SessionConfig::default(),
            schema.clone(),
            RoleSpawnpoints::new(&[], &Facility::default(), &mut rand::thread_rng()),
            Waypoints::default(),
            None,
            20,
        );
        let mut players = Players::test_roster(&[]);
        let mut world = World::new();
        let mut server = MirrorServer::new(ServerConfig::default());
        let mut doors = Doors::new(schema.clone());
        // Ctx requires an inert default authentication reference. No player, connection,
        // auth operation, protected datum, or network is involved in this command test.
        let mut auth = Authentication::new(AuthSettings::default(), None);
        let mut roles = ServerRoles::default();
        let mut data = sl_admin::AdminData::in_memory();
        let handlers = Handlers::new();
        let info = ServerInfo::default();
        let mut requests = Requests::default();
        let mut ctx = Ctx {
            handlers: &handlers,
            handler: HandlerKind::GameConsole,
            invoked_as: String::new(),
            info: &info,
            session: &mut session,
            players: &mut players,
            world: &mut world,
            server: &mut server,
            doors: &mut doors,
            auth: &mut auth,
            roles: &mut roles,
            data: &mut data,
            join_order: &[],
            schema: &schema,
            now: 1.0,
            utc: chrono::Utc::now(),
            requests: &mut requests,
            query: None,
        };
        let check = |ctx: &mut Ctx<'_>, ok, expected: &str| {
            assert_eq!(
                rid_list(&[], &Sender::Console, ctx),
                (ok, expected.to_owned())
            );
            for command in ["ridlist", "rids"] {
                ctx.requests.logs.clear();
                console_command_as(ctx, command, &Sender::Console);
                assert_eq!(
                    ctx.requests
                        .logs
                        .iter()
                        .map(|(text, _)| text.as_str())
                        .collect::<Vec<_>>(),
                    [expected],
                    "command alias: {command}",
                );
            }
        };
        check(&mut ctx, false, "There are no rooms!");
        let expected = "--- RID List ---\n- SyntheticParent (2)\n- SyntheticNested (2)\n- 702 (1)";
        ctx.session
            .set_rooms(Rooms::new(&facility).with_nested_room_tp_anchors(&facility, &mapgen));
        assert_eq!(ctx.session.room_count(), 2);
        check(&mut ctx, true, expected);
        // Re-running nested registration on the same roster must replace, not append.
        ctx.session.set_rooms(
            Rooms::new(&facility)
                .with_nested_room_tp_anchors(&facility, &mapgen)
                .with_nested_room_tp_anchors(&facility, &mapgen),
        );
        assert_eq!(ctx.session.room_count(), 2);
        check(&mut ctx, true, expected);
        // Rebuild with only the unnamed physical room: no stale nested identifiers.
        let rebuilt = Facility {
            rooms: vec![physical("ridlist_unnamed", 0, 90.0)],
            ..Default::default()
        };
        ctx.session
            .set_rooms(Rooms::new(&rebuilt).with_nested_room_tp_anchors(&rebuilt, &mapgen));
        assert_eq!(ctx.session.room_count(), 1);
        check(&mut ctx, false, "There are no rooms!");
    }

    #[test]
    fn command_list_skips_hidden_commands() {
        let r = Registry::of([
            CommandDef::new("a", "A.", noop).aliases(&["x", "y"]),
            CommandDef::new("b", "B.", noop).hidden(),
        ]);
        assert_eq!(
            command_list(&r, "Command list:"),
            "Command list:\na - A. - Aliases: x, y"
        );
    }

    #[test]
    fn pb1_build_info_distinguishes_runtime_from_dedicated_reference() {
        let output = build_info_text(Some("15.0.0"), crate::seasonal::holiday::CHRISTMAS);
        for expected in [
            "Game version: 15.0.0",
            "Loaded data version: 15.0.0",
            "Holiday type: Christmas",
            "Build GUID: (none, SLRusted)",
            "Unity version: Not applicable (Rust server)",
            "Dedicated reference version: 15.0.0-public-beta-1-0b66881b",
            "Reference build type: PublicBeta",
            "Reference build timestamp: 2026-12-13 23:31:04Z",
            "Reference public beta: True",
        ] {
            assert!(output.lines().any(|line| line == expected), "{expected}");
        }
        let missing = build_info_text(None, crate::seasonal::holiday::NONE);
        assert!(missing.contains("Loaded data version: Unknown"));
        assert!(!output.contains("2026-11-04"));
        let handlers = crate::admin::Handlers::new();
        for alias in ["buildinfo", "v", "ver", "version"] {
            assert_eq!(handlers.remote_admin.get(alias).unwrap().name, "buildinfo");
            assert_eq!(handlers.game_console.get(alias).unwrap().name, "buildinfo");
            assert!(handlers.client.get(alias).is_none());
        }
    }

    #[test]
    fn pb2_stock_version_primary_entry_is_shadowed_by_build_info_alias_in_ra() {
        let handlers = crate::admin::Handlers::new();
        let remote = &handlers.remote_admin;
        let console = &handlers.game_console;
        let registered: Vec<_> = remote
            .all()
            .iter()
            .filter(|command| matches!(command.name, "buildinfo" | "version"))
            .collect();
        assert_eq!(registered.len(), 2);
        assert_eq!(registered[0].name, "buildinfo");
        assert_eq!(registered[0].aliases, ["v", "ver", "version"]);
        assert_eq!(registered[1].name, "version");
        assert!(registered[1].aliases.is_empty());
        assert_eq!(
            registered[1].description,
            "Returns the version of the server."
        );
        assert_eq!(
            console.all().iter().filter(|c| c.name == "version").count(),
            0
        );
        for token in ["buildinfo", "v", "ver", "version", "VeRsIoN"] {
            for registry in [remote, console] {
                assert_eq!(registry.get(token).unwrap().name, "buildinfo");
            }
            assert!(handlers.client.get(token).is_none());
        }
    }

    #[test]
    fn pb1_role_list_includes_visible_roles_and_uses_role_id_localization() {
        let mut looked_up = Vec::new();
        let text = role_list_text(|id, fallback| {
            looked_up.push(id);
            match id {
                1 => "Class-D Personnel".to_owned(),
                30 => "SCP-953".to_owned(),
                _ => fallback.to_owned(),
            }
        });
        for line in [
            "Role #001 : ClassD - \"Class-D Personnel\"",
            "Role #022 : Filmmaker - \"Film Maker\"",
            "Role #030 : Scp953 - \"SCP-953\"",
            "Role #031 : DrivableChaosCar - \"DrivableChaosCar\"",
        ] {
            assert!(text.lines().any(|entry| entry == line), "{line}");
        }
        assert!(!text.contains("Role #017") && !text.contains("Role #024"));
        assert!(!looked_up.contains(&22), "custom names are not translated");
        assert!(looked_up.contains(&30) && looked_up.contains(&31));
        let fallback = role_list_text(|_, name| name.to_owned());
        assert!(fallback.contains("Role #030 : Scp953 - \"Scp953\""));
        let handlers = crate::admin::Handlers::new();
        assert!(handlers.game_console.get("rolelist").is_some());
        assert!(handlers.remote_admin.get("rolelist").is_none());
        assert!(handlers.client.get("rolelist").is_none());
    }

    #[test]
    fn pb1_tps_uses_nearest_even_for_midpoints() {
        assert_eq!(tps_text(58.5, 120), "TPS: 58/120");
        assert_eq!(tps_text(59.5, 120), "TPS: 60/120");
        assert_eq!(tps_text(58.500_001, 120), "TPS: 59/120");
    }

    #[test]
    fn pb1_httpinfo_routes_console_only_and_reports_loaded_http_config() {
        let handlers = crate::admin::Handlers::new();
        for name in ["httpinfo", "httpconfig", "httpconfiguration"] {
            assert_eq!(handlers.game_console.get(name).unwrap().name, "httpinfo");
            assert!(handlers.remote_admin.get(name).is_none());
            assert!(handlers.client.get(name).is_none());
        }

        let mut info = ServerInfo::default();
        let inactive = http_info_text(&info);
        assert!(inactive.contains("HTTP client: ureq (outbound Central Server)"));
        assert!(inactive.contains("Encryption: rustls with WebPKI roots for HTTPS"));
        assert!(inactive.contains("Weak security override: unavailable"));
        assert!(
            inactive
                .ends_with("Key refresh at startup: disabled\nPublic listing at startup: disabled")
        );

        info.central_http_key_refresh = true;
        assert!(
            http_info_text(&info)
                .ends_with("Key refresh at startup: enabled\nPublic listing at startup: disabled")
        );
        info.central_http_key_refresh = false;
        info.central_http_listing = true;
        assert!(
            http_info_text(&info)
                .ends_with("Key refresh at startup: disabled\nPublic listing at startup: enabled")
        );
    }

    #[test]
    fn config_has_reload() {
        assert!(config_subcommands().get("rld").is_some());
    }

    #[test]
    fn id_response_matches_the_console_and_player_branches() {
        assert_eq!(
            id_response(None),
            (
                false,
                "You must join a server to execute this command.".to_owned()
            )
        );
        assert_eq!(
            id_response(Some(7)),
            (true, "Your Player ID on the current server: 7".to_owned())
        );
    }
    #[test]
    fn ping_is_the_round_trip_in_milliseconds() {
        assert_eq!(ping_ms(None), 0);
        assert_eq!(ping_ms(Some(0.0125)), 12);
        assert_eq!(ping_ms(Some(0.0126)), 12);
    }
}
