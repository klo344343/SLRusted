# Dedicated server configuration

The shared configuration root defaults to `%APPDATA%/SCP Secret Laboratory`
on Windows and `~/.config/SCP Secret Laboratory` on Linux. On Linux an
absolute `XDG_CONFIG_HOME` replaces `~/.config`. For a portable installation,
put `hoster_policy.txt` next to the launcher's working directory with
`gamedir_for_configs: true`. The working-directory policy takes precedence
over the policy in the platform's default root. `-appdatapath` takes
precedence over `[admin].app_folder` in legacy TOML and the hoster policy.
`-configpath` selects an existing directory for per-port files.

## First startup

The server initializes `hoster_policy.txt` when needed and creates these
per-port files under `config/<UDP port>`.

- `config_gameplay.txt`
- `config_remoteadmin.txt`
- `config_sharing.txt`
- `UserIdBans.txt` and `IpBans.txt`
- `UserIDWhitelist.txt` and `UserIDReservedSlots.txt`
- `mutes.txt`

For gameplay the server reads a local `ConfigTemplates` template if present.
Otherwise it writes a commented list of supported and recognized keys and uses
its built-in getter defaults. Those defaults can differ from values supplied by
the original distribution's active template. Use the exact filenames above
when moving a port directory to a case-sensitive filesystem.

`config_sharing.txt` can redirect administrative lists or shared groups to
`config/<share name>` under the same root. Copy shared folders alongside the
port directories when migrating. The gameplay database share is recognized
but has no implementation.

Use `slrusted.toml` for runtime and worker settings, telemetry, data paths and
other Rust-specific options. An explicit overlapping TOML key retains priority
for existing deployments. TOML defaults no longer override neighboring keys
from `config_gameplay.txt`. Command-line values take priority.

Vanilla text files accept UTF-8 with or without a BOM and LF or CRLF. Keep the
server stopped while copying configuration between machines. Gameplay and
sharing files are watched for changes. A change to the bind, UDP port or
root takes effect after restart. Remote Admin config validation can comment
out malformed lines and add missing permission keys.
