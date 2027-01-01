//! KeycardDetailSynchronizer's serial-indexed payloads, in prefab Details order.
use mirror_proto::{NetworkWriter, message_id, pack};
use serde::Deserialize;

pub const DETAILS: &str = "InventorySystem.Items.Keycards.KeycardDetailSynchronizer+DetailsSyncMsg";

/// `KeycardItem.MsgType` within an `AutosyncMessage`.
pub mod autosync {
    pub const CUSTOM: u8 = 0;
    pub const ON_KEYCARD_USED: u8 = 1;
    pub const INSPECT: u8 = 2;
    pub const NEW_PLAYER_FULL_RESYNC: u8 = 3;
}

/// `ChaosKeycardItem.ChaosMsgType` nested under `KeycardItem.MsgType.Custom`.
pub mod chaos {
    pub const SNAKE_SYNC: u8 = 0;
    pub const SNAKE_FULL_SYNC: u8 = 1;
    pub const SNAKE_MOVEMENT: u8 = 2;
    pub const USE_DETAILS: u8 = 3;
}

pub(crate) mod snake;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CardOptions {
    pub name: Option<String>,
    pub holder: Option<String>,
    pub label: Option<String>,
    pub serial_number: Option<String>,
    pub containment: u8,
    pub armory: u8,
    pub admin: u8,
    pub permission_color: Option<[u8; 4]>,
    pub tint: Option<[u8; 4]>,
    pub label_color: Option<[u8; 4]>,
    pub wear: u8,
    pub rank: u8,
}

impl CardOptions {
    pub fn validate(&self) -> Result<(), String> {
        if [self.containment, self.armory, self.admin]
            .iter()
            .any(|v| *v > 3)
        {
            return Err("card permission levels must be 0..3".into());
        }
        if self
            .serial_number
            .as_ref()
            .is_some_and(|s| s.len() > 32 || !s.bytes().all(|b| b.is_ascii_digit()))
        {
            return Err("card serial_number must contain at most 32 digits".into());
        }
        if [&self.name, &self.holder, &self.label]
            .iter()
            .any(|s| s.as_ref().is_some_and(|s| s.len() > 128))
        {
            return Err("card text must be at most 128 UTF-8 bytes".into());
        }
        Ok(())
    }
}

/// `NametagDetail`'s `KeycardWordsCollection` references and the prefab's `Customizable`
/// flag, which decide the written text (`WriteDefault`/`WriteNewPickup`/`WriteNewItem`).
/// Every prefix collection holds a single word, so `Words.RandomItem()` is deterministic.
#[derive(Clone, Debug, Default)]
pub struct Nametag {
    /// `_fallbackPrefix.Words`, empty when the collection is null.
    pub fallback_prefix: Vec<String>,
    /// `_roleBasedPrefixes`: the roles the override applies to and its collection's words.
    pub role_prefixes: Vec<(Vec<i32>, Vec<String>)>,
    /// `_fakeNamesPeople.Words`.
    pub people: Vec<String>,
    /// `_fakeNamesScp914.Words`.
    pub scp914: Vec<String>,
    /// `KeycardItem.Customizable`: `WriteNewItem` writes the client-set name instead of the
    /// owner's `NicknameSync.DisplayName`.
    pub customizable: bool,
}

impl Nametag {
    /// `WriteNameWithPrefix`'s collection lookup: the first `_roleBasedPrefixes` entry whose
    /// `Roles` contains the role, else `_fallbackPrefix`.
    fn prefix(&self, role: i8) -> Option<&str> {
        let mut words = &self.fallback_prefix;
        for (roles, list) in &self.role_prefixes {
            if roles.contains(&i32::from(role)) {
                words = list;
                break;
            }
        }
        words.first().map(String::as_str)
    }

    /// `WriteNameWithPrefix`.
    fn with_prefix(&self, name: &str, role: i8) -> String {
        match self.prefix(role) {
            Some(prefix) => format!("{prefix} {name}"),
            None => name.to_owned(),
        }
    }

    /// `WriteNewPickup`'s fake name: the SCP-914 list inside `RoomName.Lcz914`, `People`
    /// elsewhere. The game draws an unseeded random word; the serial keeps one card's name
    /// stable across resends.
    fn pickup_word(&self, scp914: bool, seed: u16) -> Option<String> {
        let preferred = if scp914 { &self.scp914 } else { &self.people };
        let words = if preferred.is_empty() {
            &self.people
        } else {
            preferred
        };
        (!words.is_empty()).then(|| words[seed as usize % words.len()].clone())
    }
}

/// Which `KeycardDetailSynchronizer` write path produces a payload.
#[derive(Clone, Copy, Debug)]
pub enum CardOrigin<'a> {
    /// `ApplyTemplateDetails` / `WriteDefault`: what the prefab shows before any sync message.
    Template,
    /// `ServerProcessPickup` / `WriteNewPickup`: a card lying in the world.
    Pickup { scp914: bool, seed: u16 },
    /// `ServerProcessItem` / `WriteNewItem`: a card added to an inventory. `owner` is the
    /// `NicknameSync.DisplayName` of the player it was added to (`None` when unknown), `role`
    /// their `RoleTypeId` (the prefix override lookup).
    Item { owner: Option<&'a str>, role: i8 },
}

/// `NametagDetail`'s text for one write path.
fn nametag_text(
    options: &CardOptions,
    nametag: Option<&Nametag>,
    origin: CardOrigin<'_>,
) -> Option<String> {
    let Some(nametag) = nametag else {
        // Without the extracted word lists keep the previous behaviour (the prefab default).
        return options
            .holder
            .clone()
            .or_else(|| Some("Name Not Set".to_owned()));
    };
    match origin {
        CardOrigin::Template => Some(nametag.with_prefix("Name Not Set", crate::roles::role::NONE)),
        CardOrigin::Pickup { scp914, seed } => {
            let word = nametag.pickup_word(scp914, seed)?;
            if scp914 {
                // The 914 branch writes the word alone, without the prefix.
                Some(word)
            } else {
                Some(nametag.with_prefix(&word, crate::roles::role::NONE))
            }
        }
        CardOrigin::Item { owner, role } => {
            if nametag.customizable {
                options.holder.clone()
            } else {
                owner.map(|owner| nametag.with_prefix(owner, role))
            }
        }
    }
}

pub fn payload(
    details: &[String],
    serial: u16,
    options: &CardOptions,
    nametag: Option<&Nametag>,
    origin: CardOrigin<'_>,
) -> Result<Vec<u8>, String> {
    options.validate()?;
    let mut w = NetworkWriter::new();
    for detail in details {
        match detail.rsplit('.').next().unwrap_or(detail) {
            "CustomItemNameDetail" => {
                w.write_string(options.name.as_deref());
            }
            "CustomPermsDetail" => {
                w.write_u16(crate::inventory::level_permissions(
                    options.containment as i64,
                    options.armory as i64,
                    options.admin as i64,
                ));
                w.write_bool(options.permission_color.is_some());
                if let Some(color) = options.permission_color {
                    w.write_bytes(&color);
                }
            }
            "CustomTintDetail" => {
                w.write_bytes(&options.tint.unwrap_or([255; 4]));
            }
            "CustomLabelDetail" => {
                w.write_string(options.label.as_deref())
                    .write_bytes(&options.label_color.unwrap_or([255; 4]));
            }
            "NametagDetail" => {
                let text = nametag_text(options, nametag, origin);
                w.write_string(text.as_deref());
            }
            "CustomSerialNumberDetail" => {
                w.write_string(options.serial_number.as_deref());
            }
            "SerialNumberDetail" => {
                w.write_u64(serial as u64).write_u8(0);
            }
            "CustomWearDetail" => {
                w.write_u8(options.wear);
            }
            "CustomRankDetail" => {
                w.write_u8(options.rank);
            }
            // Predefined details are applied directly from the client's prefab.
            "PredefinedPermsDetail"
            | "PredefinedRankDetail"
            | "PredefinedTintDetail"
            | "PredefinedWearDetail"
            | "TranslatedLabelDetail" => {}
            name => return Err(format!("unsupported keycard detail {name}")),
        }
    }
    if w.len() > 2048 {
        return Err("keycard payload is too large".into());
    }
    Ok(w.into_bytes())
}

pub fn message(serial: u16, payload: &[u8]) -> Vec<u8> {
    let mut w = NetworkWriter::new();
    // WriteArraySegment writes a fixed int length, unlike WriteBytesAndSize.
    w.write_u16(serial)
        .write_i32(payload.len() as i32)
        .write_bytes(payload);
    pack(message_id(DETAILS), w.as_bytes())
}

/// `Misc.TryParseColor`: the named colours (exact, case-sensitive) or `#RRGGBB[AA]` hex
/// (the `#` is optional). Anything else fails; the callers keep their previous colour.
pub fn try_parse_color(input: &str) -> Option<[u8; 4]> {
    const NAMED: &[(&str, [u8; 4])] = &[
        ("red", [255, 0, 0, 255]),
        ("cyan", [0, 255, 255, 255]),
        ("blue", [0, 0, 255, 255]),
        ("darkblue", [0, 0, 139, 255]),
        ("lightblue", [173, 216, 230, 255]),
        ("purple", [128, 0, 128, 255]),
        ("yellow", [255, 255, 0, 255]),
        ("lime", [0, 255, 0, 255]),
        ("fuchsia", [255, 0, 255, 255]),
        ("white", [255, 255, 255, 255]),
        ("silver", [192, 192, 192, 255]),
        ("gray", [128, 128, 128, 255]),
        ("grey", [128, 128, 128, 255]),
        ("black", [0, 0, 0, 255]),
        ("orange", [255, 165, 0, 255]),
        ("brown", [165, 42, 42, 255]),
        ("maroon", [128, 0, 0, 255]),
        ("green", [0, 128, 0, 255]),
        ("olive", [128, 128, 0, 255]),
        ("navy", [0, 0, 128, 255]),
        ("teal", [0, 128, 128, 255]),
        ("aqua", [0, 255, 255, 255]),
        ("magenta", [255, 0, 255, 255]),
    ];
    if input.is_empty() {
        return None;
    }
    if let Some((_, color)) = NAMED.iter().find(|(name, _)| *name == input) {
        return Some(*color);
    }
    let hex = input.strip_prefix('#').unwrap_or(input);
    if hex.len() < 6 {
        return None;
    }
    let byte = |s: &str| u8::from_str_radix(s, 16).ok();
    let r = byte(&hex[0..2])?;
    let g = byte(&hex[2..4])?;
    let b = byte(&hex[4..6])?;
    let a = if hex.len() >= 8 {
        byte(&hex[6..8])?
    } else {
        255
    };
    Some([r, g, b, a])
}

/// One `ICustomizableDetail` of the RA `customkeycard` command: its `CommandArguments`
/// (the usage lines) and the `CardOptions` fields its `ParseArguments` fills.
pub struct DetailSpec {
    /// The detail's short class name (`detailBase.GetType().Name` in the parse error).
    pub name: &'static str,
    pub usage: &'static [&'static str],
}

/// The `ICustomizableDetail` implementations, by short class name.
pub fn detail_spec(name: &str) -> Option<DetailSpec> {
    Some(match name {
        "CustomItemNameDetail" => DetailSpec {
            name: "CustomItemNameDetail",
            usage: &["Inventory item name (use '_' instead of spaces)"],
        },
        "CustomPermsDetail" => DetailSpec {
            name: "CustomPermsDetail",
            usage: &[
                "Containment level (0-3)",
                "Armory level (0-3)",
                "Admin level (0-3)",
                "Permission color (hex, name, or 'default')",
            ],
        },
        "CustomTintDetail" => DetailSpec {
            name: "CustomTintDetail",
            usage: &["Primary tint color (hex or name)"],
        },
        "CustomLabelDetail" => DetailSpec {
            name: "CustomLabelDetail",
            usage: &[
                "Label (use '_' instead of spaces)",
                "Label text color (hex or name)",
            ],
        },
        "NametagDetail" => DetailSpec {
            name: "NametagDetail",
            usage: &["Card holder name (use '_' instead of spaces)"],
        },
        "CustomSerialNumberDetail" => DetailSpec {
            name: "CustomSerialNumberDetail",
            usage: &["Serial number"],
        },
        "CustomWearDetail" => DetailSpec {
            name: "CustomWearDetail",
            usage: &["Wear level (index)"],
        },
        "CustomRankDetail" => DetailSpec {
            name: "CustomRankDetail",
            usage: &["Rank detail option (index)"],
        },
        _ => return None,
    })
}

/// `ParseArguments` of one detail over its command arguments. `Err` carries the message the
/// C# exception would have (the command prefixes the detail's class name).
pub fn parse_detail_arguments(
    name: &str,
    args: &[&str],
    options: &mut CardOptions,
) -> Result<(), String> {
    match name {
        "CustomItemNameDetail" => options.name = Some(args[0].replace('_', " ")),
        "CustomPermsDetail" => {
            // TryParseColor first: a failed colour leaves null ("default").
            options.permission_color = try_parse_color(args[3]);
            options.containment = parse_level(args[0])?;
            options.armory = parse_level(args[1])?;
            options.admin = parse_level(args[2])?;
        }
        "CustomTintDetail" => {
            // A failed TryParseColor leaves the previous static colour; the command starts
            // from the default (white).
            options.tint = Some(try_parse_color(args[0]).unwrap_or([255; 4]));
        }
        "CustomLabelDetail" => {
            options.label = Some(args[0].replace('_', " "));
            options.label_color = Some(try_parse_color(args[1]).unwrap_or([255; 4]));
        }
        "NametagDetail" => options.holder = Some(args[0].replace('_', " ")),
        "CustomSerialNumberDetail" => options.serial_number = Some(args[0].to_owned()),
        "CustomWearDetail" => {
            options.wear = args[0]
                .parse::<u8>()
                .map_err(|_| "The input string was not in a correct format.")?;
        }
        "CustomRankDetail" => {
            let index = args[0]
                .parse::<i32>()
                .map_err(|_| "The input string was not in a correct format.")?;
            // WriteCustom: (byte)(Mathf.Abs(index) % options.Length); the variant count is
            // validated later against the prefab.
            options.rank = index.unsigned_abs() as u8;
        }
        _ => return Err(format!("unsupported detail {name}")),
    }
    Ok(())
}

/// `int.Parse` for a permission level; the 0..3 range is checked by `CardOptions::validate`.
fn parse_level(text: &str) -> Result<u8, String> {
    let value = text
        .parse::<i32>()
        .map_err(|_| "The input string was not in a correct format.")?;
    u8::try_from(value)
        .map_err(|_| "Value was either too large or too small for an unsigned byte.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_match_the_named_list_and_hex_forms() {
        assert_eq!(try_parse_color("red"), Some([255, 0, 0, 255]));
        assert_eq!(try_parse_color("grey"), Some([128, 128, 128, 255]));
        assert_eq!(try_parse_color("#FF8000"), Some([255, 128, 0, 255]));
        assert_eq!(try_parse_color("ff800040"), Some([255, 128, 0, 64]));
        assert_eq!(try_parse_color("default"), None);
        assert_eq!(try_parse_color(""), None);
        assert_eq!(try_parse_color("#12345"), None);
        assert_eq!(try_parse_color("#GG0000"), None);
        // The named list is case-sensitive (the C# switch is ordinal).
        assert_eq!(try_parse_color("Red"), None);
    }

    fn nametag_payload(
        origin: CardOrigin<'_>,
        tag: Option<&Nametag>,
        options: &CardOptions,
    ) -> String {
        let details = vec!["InventorySystem.Items.Keycards.NametagDetail".to_owned()];
        let bytes = payload(&details, 7, options, tag, origin).unwrap();
        mirror_proto::NetworkReader::new(&bytes)
            .read_string()
            .unwrap()
            .unwrap_or_default()
    }

    #[test]
    fn nametag_follows_the_three_write_paths() {
        // `KeycardOperative`'s data: `_fallbackPrefix` "Pvt.", an override for
        // `RoleTypeId.NtfSpecialist` with "Spec.".
        let tag = Nametag {
            fallback_prefix: vec!["Pvt.".to_owned()],
            role_prefixes: vec![(
                vec![i32::from(crate::roles::role::NTF_SPECIALIST)],
                vec!["Spec.".to_owned()],
            )],
            people: vec!["Atkins".to_owned()],
            scp914: vec!["Q0hBSVI".to_owned()],
            customizable: false,
        };
        let options = CardOptions::default();
        assert_eq!(
            nametag_payload(CardOrigin::Template, Some(&tag), &options),
            "Pvt. Name Not Set"
        );
        assert_eq!(
            nametag_payload(
                CardOrigin::Pickup {
                    scp914: false,
                    seed: 7
                },
                Some(&tag),
                &options
            ),
            "Pvt. Atkins"
        );
        // The SCP-914 branch writes the word alone, without the prefix.
        assert_eq!(
            nametag_payload(
                CardOrigin::Pickup {
                    scp914: true,
                    seed: 7
                },
                Some(&tag),
                &options
            ),
            "Q0hBSVI"
        );
        assert_eq!(
            nametag_payload(
                CardOrigin::Item {
                    owner: Some("Bright"),
                    role: crate::roles::role::SCIENTIST
                },
                Some(&tag),
                &options
            ),
            "Pvt. Bright"
        );
        // The owner's role selects the override (`_roleBasedPrefixes`).
        assert_eq!(
            nametag_payload(
                CardOrigin::Item {
                    owner: Some("Bright"),
                    role: crate::roles::role::NTF_SPECIALIST
                },
                Some(&tag),
                &options
            ),
            "Spec. Bright"
        );
        // A customizable prefab writes its `_customNametag` instead of the owner (null when
        // the card was not configured).
        let custom = Nametag {
            customizable: true,
            ..tag.clone()
        };
        assert_eq!(
            nametag_payload(
                CardOrigin::Item {
                    owner: Some("Bright"),
                    role: crate::roles::role::NONE
                },
                Some(&custom),
                &options
            ),
            ""
        );
        let configured = CardOptions {
            holder: Some("Someone".to_owned()),
            ..CardOptions::default()
        };
        assert_eq!(
            nametag_payload(
                CardOrigin::Item {
                    owner: Some("Bright"),
                    role: crate::roles::role::NONE
                },
                Some(&custom),
                &configured
            ),
            "Someone"
        );
        // No prefix collection (`KeycardJanitor`): the bare name.
        let bare = Nametag {
            fallback_prefix: Vec::new(),
            role_prefixes: Vec::new(),
            ..tag.clone()
        };
        assert_eq!(
            nametag_payload(CardOrigin::Template, Some(&bare), &options),
            "Name Not Set"
        );
        assert_eq!(
            nametag_payload(
                CardOrigin::Pickup {
                    scp914: false,
                    seed: 7
                },
                Some(&bare),
                &options
            ),
            "Atkins"
        );
        // Without extracted words the previous default is kept.
        assert_eq!(
            nametag_payload(
                CardOrigin::Pickup {
                    scp914: false,
                    seed: 7
                },
                None,
                &options
            ),
            "Name Not Set"
        );
    }

    #[test]
    fn detail_arguments_fill_the_options() {
        let mut o = CardOptions::default();
        parse_detail_arguments("CustomItemNameDetail", &["My_Card"], &mut o).unwrap();
        assert_eq!(o.name.as_deref(), Some("My Card"));
        parse_detail_arguments("CustomPermsDetail", &["1", "2", "3", "red"], &mut o).unwrap();
        assert_eq!((o.containment, o.armory, o.admin), (1, 2, 3));
        assert_eq!(o.permission_color, Some([255, 0, 0, 255]));
        parse_detail_arguments("CustomPermsDetail", &["0", "0", "0", "default"], &mut o).unwrap();
        assert_eq!(o.permission_color, None);
        assert!(
            parse_detail_arguments("CustomPermsDetail", &["x", "0", "0", "red"], &mut o).is_err()
        );
        parse_detail_arguments("CustomWearDetail", &["2"], &mut o).unwrap();
        assert_eq!(o.wear, 2);
        parse_detail_arguments("CustomRankDetail", &["-3"], &mut o).unwrap();
        assert_eq!(o.rank, 3);
    }
}
