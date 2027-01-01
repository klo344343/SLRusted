//! `ICommand` and `CommandHandler`: Remote Admin commands by name and alias, case-insensitive,
//! in registration order (`Dictionary` keeps insertion order, and the client's command list
//! follows it).

use mirror_proto::NetworkWriter;

use super::{COMMAND_DESCRIPTION_SYNC_MAX_LENGTH, Ctx, Sender};

/// What a command returns: `ICommand.Execute`'s result and its `response`.
pub type Outcome = (bool, String);

/// A command's `Execute`.
pub type RunFn = fn(&[&str], &Sender, &mut Ctx) -> Outcome;

/// `ICommand` (+ `IUsageProvider`, `IHiddenCommand`, and `ICommandHandler` for parent
/// commands).
#[derive(Clone, Copy)]
pub struct CommandDef {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub description: &'static str,
    /// `IUsageProvider.Usage`; `None` when the command has none.
    pub usage: Option<&'static [&'static str]>,
    /// `IHiddenCommand`.
    pub hidden: bool,
    pub run: RunFn,
    /// A `ParentCommand`'s subcommands, in registration order.
    pub subcommands: Option<fn() -> Registry>,
}

impl CommandDef {
    pub const fn new(name: &'static str, description: &'static str, run: RunFn) -> Self {
        Self {
            name,
            aliases: &[],
            description,
            usage: None,
            hidden: false,
            run,
            subcommands: None,
        }
    }

    pub const fn aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    pub const fn usage(mut self, usage: &'static [&'static str]) -> Self {
        self.usage = Some(usage);
        self
    }

    pub const fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }

    pub const fn subcommands(mut self, subcommands: fn() -> Registry) -> Self {
        self.subcommands = Some(subcommands);
        self
    }

    /// `HelpProviderExtensions.DisplayCommandUsage`.
    pub fn display_usage(&self) -> String {
        let mut out = String::new();
        for u in self.usage.unwrap_or(&[]) {
            out.push('[');
            out.push_str(
                &u.replace("%player%", "PlayerIDs/PlayerNames")
                    .replace("%role%", "Role Name")
                    .replace("%door%", "Door Name")
                    .replace("%item%", "Item ID"),
            );
            out.push_str("] ");
        }
        out
    }
}

/// `CommandHandler`.
#[derive(Clone, Default)]
pub struct Registry {
    commands: Vec<CommandDef>,
}

impl Registry {
    pub fn new() -> Self {
        Self::default()
    }

    /// A handler with these commands, in order.
    pub fn of(commands: impl IntoIterator<Item = CommandDef>) -> Self {
        let mut r = Self::new();
        for c in commands {
            r.register(c);
        }
        r
    }

    /// `CommandHandler.RegisterCommand`. A duplicate name or alias throws in C#; here it is a
    /// programming error.
    pub fn register(&mut self, command: CommandDef) {
        assert!(
            !command.name.trim().is_empty(),
            "command text cannot be empty"
        );
        for name in std::iter::once(command.name).chain(command.aliases.iter().copied()) {
            assert!(
                self.get(name).is_none(),
                "command or alias {name} is registered twice"
            );
        }
        self.commands.push(command);
    }

    /// PB2 Remote Admin has both a primary VersionCommand and the BuildInfoCommand
    /// alias "version". Stock CommandHandler keeps names and aliases in separate
    /// dictionaries, so the existing alias shadows this one specific primary name.
    /// Keep the ordinary duplicate checks strict for every other registration.
    pub(super) fn register_stock_version(&mut self, command: CommandDef) {
        assert_eq!(command.name, "version");
        assert!(command.aliases.is_empty());
        assert_eq!(self.get("version").map(|c| c.name), Some("buildinfo"));
        assert!(
            !self
                .commands
                .iter()
                .any(|c| c.name.eq_ignore_ascii_case("version")),
            "primary version command is registered twice"
        );
        self.commands.push(command);
    }

    /// `CommandHandler.TryGetCommand`: an alias first, then the command name, ignoring case.
    pub fn get(&self, query: &str) -> Option<&CommandDef> {
        let by_alias = self.commands.iter().find(|c| {
            c.aliases
                .iter()
                .any(|a| !a.trim().is_empty() && a.eq_ignore_ascii_case(query))
        });
        by_alias.or_else(|| {
            self.commands
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(query))
        })
    }

    /// `CommandHandler.AllCommands`.
    pub fn all(&self) -> &[CommandDef] {
        &self.commands
    }

    /// `ParentCommand.Execute`: a subcommand by its first argument, or the parent's own
    /// behaviour.
    pub fn execute_parent(
        &self,
        args: &[&str],
        sender: &Sender,
        ctx: &mut Ctx,
        parent: RunFn,
    ) -> Outcome {
        match args.first().and_then(|a| self.get(a)) {
            Some(sub) => (sub.run)(&args[1..], sender, ctx),
            None => parent(args, sender, ctx),
        }
    }

    /// `QueryProcessor.ParseCommandsToStruct` + the `TargetUpdateCommandList` payload
    /// (`CommandData[]`: command, usage, description, alias of, hidden).
    pub fn write_command_list(&self, w: &mut NetworkWriter) {
        // (command, usage, description, alias of, hidden)
        type Row<'a> = (
            &'a str,
            Option<&'a [&'a str]>,
            Option<String>,
            Option<&'a str>,
            bool,
        );
        let mut entries: Vec<Row> = Vec::new();
        for c in &self.commands {
            let description = if c.description.trim().is_empty() {
                None
            } else if c.description.chars().count() > COMMAND_DESCRIPTION_SYNC_MAX_LENGTH {
                let cut: String = c
                    .description
                    .chars()
                    .take(COMMAND_DESCRIPTION_SYNC_MAX_LENGTH)
                    .collect();
                Some(cut + "...")
            } else {
                Some(c.description.to_owned())
            };
            entries.push((c.name, c.usage, description, None, c.hidden));
            for alias in c.aliases {
                entries.push((alias, None, None, Some(c.name), c.hidden));
            }
        }
        w.write_array_len(Some(entries.len()));
        for (command, usage, description, alias_of, hidden) in entries {
            w.write_string(Some(command));
            match usage {
                Some(usage) => {
                    w.write_array_len(Some(usage.len()));
                    for u in usage {
                        w.write_string(Some(u));
                    }
                }
                None => {
                    w.write_array_len(None);
                }
            }
            w.write_string(description.as_deref());
            w.write_string(alias_of);
            w.write_bool(hidden);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noop(_: &[&str], _: &Sender, _: &mut Ctx) -> Outcome {
        (true, String::new())
    }

    const PING: CommandDef = CommandDef::new("ping", "Pings.", noop)
        .aliases(&["p"])
        .usage(&["%player%"]);

    #[test]
    fn lookup_ignores_case_and_follows_aliases() {
        let mut r = Registry::new();
        r.register(PING);
        assert_eq!(r.get("PING").map(|c| c.name), Some("ping"));
        assert_eq!(r.get("P").map(|c| c.name), Some("ping"));
        assert!(r.get("pong").is_none());
        assert_eq!(PING.display_usage(), "[PlayerIDs/PlayerNames] ");
    }

    #[test]
    #[should_panic]
    fn duplicate_alias_panics() {
        let mut r = Registry::new();
        r.register(PING);
        r.register(CommandDef { name: "p", ..PING });
    }

    #[test]
    fn command_list_payload() {
        let mut r = Registry::new();
        r.register(PING);
        let mut w = NetworkWriter::new();
        r.write_command_list(&mut w);
        let mut expected = NetworkWriter::new();
        expected.write_array_len(Some(2));
        expected
            .write_string(Some("ping"))
            .write_array_len(Some(1))
            .write_string(Some("%player%"))
            .write_string(Some("Pings."))
            .write_string(None)
            .write_bool(false);
        expected
            .write_string(Some("p"))
            .write_array_len(None)
            .write_string(None)
            .write_string(Some("ping"))
            .write_bool(false);
        assert_eq!(w.as_bytes(), expected.as_bytes());
    }
}
