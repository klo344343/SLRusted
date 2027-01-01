//! Modular firearm subsystem (`ModularAutosyncItem` / `Firearm`): dispatches across
//! `automatic`, `revolver`, `shotgun` (`buckshot`), `disruptor` and `scp127` archetypes,
//! plus shared `attachments`, `inaccuracy` and `audio_penalty` modules.

pub(crate) mod animator;
pub mod attachments;
pub mod audio;
pub mod audio_penalty;
pub mod automatic;
pub mod buckshot;
pub mod disruptor;
pub mod inaccuracy;
mod inspector;
pub mod revolver;
pub mod scp127;
pub mod scp127_voice;
pub mod shotgun;
pub mod types;

use std::collections::HashMap;

use mirror_proto::{NetworkReader, NetworkWriter, ReadError};

use crate::fpc::write_player_id;
use crate::hume_shield::HumeProvider;
use crate::motor::MobilityModifiers;
use crate::waypoints::RelativePosition;

pub use attachments::param;
pub use types::{
    AddReason, AmmoBank, AudioRequest, Backtrack, BarrelOffset, DisruptorExplosion, DropAction,
    Effect, ImpactSettings, OwnerContext, Shot, ShotKind, To, barrel_rays,
};

use animator::{AnimationRates, DrawAnimation, DrawInputs, DrawPlayback};
use attachments::AttachmentTable;
use types::{RawFirearm, RawItems};

pub const AUTOSYNC_MESSAGE: &str = "InventorySystem.Items.Autosync.AutosyncMessage";
pub const ATTACHMENT_CODE: &str =
    "InventorySystem.Items.Firearms.Attachments.AttachmentCodeSync+AttachmentCodeMessage";
pub const ATTACHMENT_CODE_PACK: &str =
    "InventorySystem.Items.Firearms.Attachments.AttachmentCodeSync+AttachmentCodePackMessage";
pub const ATTACHMENTS_PREFERENCE: &str =
    "InventorySystem.Items.Firearms.Attachments.AttachmentsSetupPreference";

#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum ArchetypeTemplate {
    Automatic(automatic::Template),
    Revolver(revolver::Template),
    Shotgun(shotgun::Template),
    Disruptor(disruptor::Template),
    Scp127(scp127::Template),
}

#[derive(Clone, Debug)]
pub enum ArchetypeState {
    Automatic(automatic::State),
    Revolver(revolver::State),
    Shotgun(shotgun::State),
    Disruptor(disruptor::State),
    // Boxed because the voice manager's per-instance state is much larger than the other
    // archetypes; keeping `ArchetypeState` small avoids padding every firearm instance.
    Scp127(Box<scp127::State>),
}

/// A firearm prefab.
#[derive(Clone, Debug)]
pub struct FirearmTemplate {
    pub item_type: i32,
    pub ammo_type: i32,
    pub damage: f32,
    pub penetration: f32,
    pub full_damage_distance: f32,
    pub falloff_distance: f32,
    pub inaccuracy: f32,
    pub attachment_table: AttachmentTable,
    pub inaccuracy_tmpl: inaccuracy::Template,
    pub audio_penalty_tmpl: audio_penalty::Template,
    pub archetype: ArchetypeTemplate,
    limited_draw: Option<DrawAnimation>,
    inspector: Option<inspector::Template>,
}

impl FirearmTemplate {
    fn parse(item_type: i32, raw: &RawFirearm, item_fields: &serde_json::Value) -> Option<Self> {
        let archetype = if let Some(t) = scp127::Template::parse(item_type, raw, item_fields) {
            ArchetypeTemplate::Scp127(t)
        } else if let Some(t) = disruptor::Template::parse(item_type, raw, item_fields) {
            ArchetypeTemplate::Disruptor(t)
        } else if let Some(t) = revolver::Template::parse(item_type, raw, item_fields) {
            ArchetypeTemplate::Revolver(t)
        } else if let Some(t) = shotgun::Template::parse(item_type, raw, item_fields) {
            ArchetypeTemplate::Shotgun(t)
        } else {
            ArchetypeTemplate::Automatic(automatic::Template::parse(item_type, raw, item_fields)?)
        };

        let (ammo_type, damage, penetration, full_damage_distance, falloff_distance, inaccuracy) =
            match &archetype {
                ArchetypeTemplate::Automatic(t) => (
                    t.ammo_type,
                    t.damage,
                    t.penetration,
                    t.full_damage_distance,
                    t.falloff_distance,
                    t.inaccuracy,
                ),
                ArchetypeTemplate::Revolver(t) => (
                    t.ammo_type,
                    t.damage,
                    t.penetration,
                    t.full_damage_distance,
                    t.falloff_distance,
                    t.inaccuracy,
                ),
                ArchetypeTemplate::Shotgun(t) => (
                    t.ammo_type,
                    t.damage,
                    t.penetration,
                    t.full_damage_distance,
                    t.falloff_distance,
                    t.inaccuracy,
                ),
                ArchetypeTemplate::Disruptor(t) => (
                    t.ammo_type,
                    t.damage,
                    t.penetration,
                    t.full_damage_distance,
                    t.falloff_distance,
                    t.inaccuracy,
                ),
                ArchetypeTemplate::Scp127(t) => (
                    t.ammo_type,
                    t.damage,
                    t.penetration,
                    t.full_damage_distance,
                    t.falloff_distance,
                    t.inaccuracy,
                ),
            };

        let attachment_table = AttachmentTable::parse(raw, item_fields);
        let audio_penalty_tmpl = audio_penalty::Template::parse(raw, &attachment_table);
        let inaccuracy_tmpl = inaccuracy::Template::parse(raw, item_fields, &attachment_table);
        let inspector = inspector::Template::parse(raw);
        let limited_draw = if matches!(&archetype, ArchetypeTemplate::Automatic(_)) {
            None
        } else {
            DrawAnimation::parse(raw)
        };
        Some(Self {
            item_type,
            ammo_type,
            damage,
            penetration,
            full_damage_distance,
            falloff_distance,
            inaccuracy,
            attachment_table,
            inaccuracy_tmpl,
            audio_penalty_tmpl,
            archetype,
            limited_draw,
            inspector,
        })
    }

    /// The sync ids of the action and reloader subcomponents.
    pub fn action_sync_id(&self) -> u8 {
        match &self.archetype {
            ArchetypeTemplate::Automatic(t) => t.action,
            ArchetypeTemplate::Revolver(t) => t.action,
            ArchetypeTemplate::Shotgun(t) => t.action,
            ArchetypeTemplate::Disruptor(t) => t.action,
            ArchetypeTemplate::Scp127(t) => t.action,
        }
    }

    pub fn reloader_sync_id(&self) -> u8 {
        match &self.archetype {
            ArchetypeTemplate::Automatic(t) => t.reloader,
            ArchetypeTemplate::Revolver(t) => t.reloader,
            ArchetypeTemplate::Shotgun(t) => t.reloader,
            ArchetypeTemplate::Disruptor(t) => t.reloader,
            ArchetypeTemplate::Scp127(t) => t.reloader,
        }
    }

    /// `ShotBacktrackData` of a server-driven shot: no waypoint, identity rotation, no target.
    fn dummy_backtrack(w: &mut NetworkWriter) {
        RelativePosition::NONE.write(w);
        for component in [0.0f32, 0.0, 0.0, 1.0] {
            w.write_f32(component);
        }
        write_player_id(w, 0);
        RelativePosition::NONE.write(w);
    }

    /// The trigger command a server-side dummy sends when its `Shoot` key is held.
    pub fn trigger_command(&self) -> Vec<u8> {
        // `AutomaticActionModule.MessageType.StartFiring` (the only command it accepts).
        const AUTOMATIC_SHOOT: u8 = 0;
        let mut w = NetworkWriter::new();
        w.write_u8(self.action_sync_id());
        match &self.archetype {
            ArchetypeTemplate::Automatic(_) | ArchetypeTemplate::Scp127(_) => {
                w.write_u8(AUTOMATIC_SHOOT).write_u8(0).write_u8(0)
            }
            ArchetypeTemplate::Revolver(_) => w.write_u8(revolver::msg::CMD_SHOOT),
            ArchetypeTemplate::Shotgun(_) => &mut w,
            ArchetypeTemplate::Disruptor(_) => w
                .write_u8(disruptor::msg::CMD_REQUEST_START_FIRING)
                .write_bool(false),
        };
        Self::dummy_backtrack(&mut w);
        w.into_bytes()
    }

    /// The `WeaponAlt` command: the revolver's roulette or the disruptor's mode selector.
    pub fn alt_command(&self, single_selected: bool) -> Option<Vec<u8>> {
        let mut w = NetworkWriter::new();
        match &self.archetype {
            ArchetypeTemplate::Revolver(t) => w.write_u8(t.roulette),
            ArchetypeTemplate::Disruptor(t) => {
                w.write_u8(t.mode_selector).write_bool(!single_selected)
            }
            _ => return None,
        };
        Some(w.into_bytes())
    }

    /// Prefab-assigned `SimpleInspectorModule` subcomponent id, when present.
    pub fn inspector_sync_id(&self) -> Option<u8> {
        self.inspector.as_ref().map(|inspector| inspector.sync_id)
    }

    /// `LinearAdsModule`/`DisruptorAdsModule` sync id, when the prefab has one.
    pub fn ads_sync_id(&self) -> Option<u8> {
        self.inaccuracy_tmpl.ads_sync_id
    }

    /// `FlashlightAttachment` sync id, when the attachment is present in the prefab.
    pub fn flashlight_sync_id(&self) -> Option<u8> {
        self.attachment_table.flashlight_sync_id
    }

    /// `ValidateAttachmentsCode`: one attachment per slot, the first of a slot by default.
    pub fn validate_code(&self, code: u32) -> u32 {
        self.attachment_table.validate_code(code)
    }

    /// `ImpactEffectsModule`: its sync id and the settings for an attachment code.
    pub fn impact_effects(&self, code: u32) -> Option<(u8, Option<u8>, ImpactSettings)> {
        self.attachment_table.impact_effects(code)
    }

    /// `AttachmentsValue`: the parameter mixed over the enabled attachments.
    pub fn attachments_value(&self, code: u32, p: usize) -> f32 {
        self.attachment_table.value(code, p, 0)
    }

    pub fn total_weight_kg(&self, code: u32) -> f32 {
        self.attachment_table.total_weight_kg(code)
    }

    pub fn total_length_in(&self, code: u32) -> f32 {
        self.attachment_table.total_length_in(code)
    }

    pub fn ammo_max(&self, code: u32) -> i32 {
        match &self.archetype {
            ArchetypeTemplate::Automatic(t) => t.ammo_max(&self.attachment_table, code),
            ArchetypeTemplate::Revolver(t) => t.ammo_max(&self.attachment_table, code),
            ArchetypeTemplate::Shotgun(t) => t.ammo_max(&self.attachment_table, code),
            ArchetypeTemplate::Disruptor(t) => t.ammo_max(&self.attachment_table, code),
            ArchetypeTemplate::Scp127(t) => t.ammo_max(&self.attachment_table, code),
        }
    }
}

/// Firearm prefabs by item type.
#[derive(Clone, Debug, Default)]
pub struct FirearmTemplates {
    templates: HashMap<i32, FirearmTemplate>,
}

impl FirearmTemplates {
    pub fn parse(items_json: &str) -> serde_json::Result<Self> {
        let raw: RawItems = serde_json::from_str(items_json)?;
        let templates = raw
            .items
            .iter()
            .filter_map(|i| FirearmTemplate::parse(i.item_type, i.firearm.as_ref()?, &i.fields))
            .map(|t| (t.item_type, t))
            .collect();
        Ok(Self { templates })
    }

    pub fn get(&self, item_type: i32) -> Option<&FirearmTemplate> {
        self.templates.get(&item_type)
    }

    pub fn len(&self) -> usize {
        self.templates.len()
    }

    pub fn is_empty(&self) -> bool {
        self.templates.is_empty()
    }
}

/// One firearm instance (by serial).
#[derive(Clone, Debug)]
pub struct Firearm {
    pub item_type: i32,
    pub code: u32,
    pub equipped: bool,
    /// `Firearm.ServerIsPersonal`: the item came from a loadout, an admin command or SCP-2536.
    pub personal: bool,
    pub attachments: attachments::State,
    pub inaccuracy: inaccuracy::State,
    pub audio_penalty: audio_penalty::State,
    pub state: ArchetypeState,
    limited_draw: Option<DrawPlayback>,
    inspecting: bool,
    inspect_deadline: Option<f64>,
}

impl Firearm {
    pub fn magazine_ammo(&self) -> i32 {
        match &self.state {
            ArchetypeState::Automatic(s) => s.magazine_ammo(),
            ArchetypeState::Revolver(s) => s.magazine_ammo(),
            ArchetypeState::Shotgun(s) => s.magazine_ammo(),
            ArchetypeState::Disruptor(s) => s.magazine_ammo(),
            ArchetypeState::Scp127(s) => s.magazine_ammo(),
        }
    }

    pub fn chambered(&self) -> i32 {
        match &self.state {
            ArchetypeState::Automatic(s) => s.chambered(),
            ArchetypeState::Revolver(s) => s.chambered(),
            ArchetypeState::Shotgun(s) => s.chambered(),
            ArchetypeState::Disruptor(s) => s.chambered(),
            ArchetypeState::Scp127(s) => s.chambered(),
        }
    }

    pub fn cocked(&self) -> bool {
        match &self.state {
            ArchetypeState::Automatic(s) => s.cocked(),
            ArchetypeState::Revolver(s) => s.cocked(),
            ArchetypeState::Shotgun(s) => s.cocked(),
            ArchetypeState::Disruptor(s) => s.cocked(),
            ArchetypeState::Scp127(s) => s.cocked(),
        }
    }

    pub fn busy(&self) -> bool {
        match &self.state {
            ArchetypeState::Automatic(s) => s.busy(),
            ArchetypeState::Revolver(s) => s.busy(),
            ArchetypeState::Shotgun(s) => s.busy(),
            ArchetypeState::Disruptor(s) => s.busy(),
            ArchetypeState::Scp127(s) => s.busy(),
        }
    }

    /// What blocks aiming while the item is drawn (`LinearAdsModule.AllowAds`): for the
    /// revolver only the reload/unload/spin jobs, never the cocking animation or the shot
    /// cooldown; for the shotgun only the toggleable reloader's reload/unload; the other
    /// archetypes keep their full busy state.
    pub fn ads_blocking(&self) -> bool {
        match &self.state {
            ArchetypeState::Revolver(s) => s.ads_blocking(),
            ArchetypeState::Shotgun(s) => s.ads_blocking(),
            _ => self.busy(),
        }
    }
}

/// Every firearm on the server.
#[derive(Clone, Debug, Default)]
pub struct Firearms {
    pub templates: FirearmTemplates,
    instances: HashMap<u16, Firearm>,
    /// `ReflexSightAttachment.SyncData`: the packed reticle values per serial.
    reflex: HashMap<u16, u16>,
}

/// A CASSIE announcement finished playing (wave faction or SCP termination victim).
#[derive(Clone, Copy, Debug)]
pub enum CassieFinished {
    Wave(u8),
    Termination(i8),
}

impl Firearms {
    pub fn new(templates: FirearmTemplates) -> Self {
        Self {
            templates,
            instances: HashMap::new(),
            reflex: HashMap::new(),
        }
    }

    pub fn get(&self, serial: u16) -> Option<&Firearm> {
        self.instances.get(&serial)
    }

    pub fn get_mut(&mut self, serial: u16) -> Option<&mut Firearm> {
        self.instances.get_mut(&serial)
    }

    pub(crate) fn set_magazine(&mut self, serial: u16, rounds: i32) -> Option<(i32, Effect)> {
        let gun = self.instances.get_mut(&serial)?;
        let template = self.templates.get(gun.item_type)?;
        if gun.busy() || !(0..=template.ammo_max(gun.code)).contains(&rounds) {
            return None;
        }
        let (ArchetypeTemplate::Automatic(module), ArchetypeState::Automatic(state)) =
            (&template.archetype, &mut gun.state)
        else {
            return None;
        };
        Some((
            gun.item_type,
            state.set_plugin_magazine(module, serial, rounds)?,
        ))
    }

    pub fn serials(&self) -> Vec<u16> {
        let mut s: Vec<u16> = self.instances.keys().copied().collect();
        s.sort_unstable();
        s
    }

    /// Fills `out` with the sorted firearm serials, reusing its capacity (the per-tick update
    /// path, to avoid allocating a fresh Vec every call).
    pub fn serials_into(&self, out: &mut Vec<u16>) {
        out.clear();
        out.extend(self.instances.keys().copied());
        out.sort_unstable();
    }

    pub fn is_firearm(&self, item_type: i32) -> bool {
        self.templates.get(item_type).is_some()
    }

    /// `ILightEmittingItem.IsEmittingLight` for a held firearm
    /// (`AutosyncModifiersCombiner` over the light-emitting subcomponents):
    /// the flashlight attachment switched on, a night-vision scope aimed in
    /// (`NightVisionScopeAttachment`: enabled && ADS amount > 0.6), or a
    /// disruptor aimed in past the same threshold.
    pub fn is_emitting_light(&self, serial: u16) -> bool {
        let Some(f) = self.instances.get(&serial) else {
            return false;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return false;
        };
        if f.attachments
            .is_emitting_light(&tmpl.attachment_table, f.code)
        {
            return true;
        }
        if tmpl.attachment_table.night_vision_scope_enabled(f.code)
            && f.inaccuracy.ads_amount() > 0.6
        {
            return true;
        }
        matches!(f.state, ArchetypeState::Disruptor(_)) && f.inaccuracy.ads_amount() > 0.6
    }

    /// Dynamic instance weight in kilograms (`BaseWeight` + enabled attachment weights).
    pub fn weight_kg(&self, serial: u16) -> Option<f32> {
        let f = self.instances.get(&serial)?;
        let tmpl = self.templates.get(f.item_type)?;
        Some(tmpl.total_weight_kg(f.code))
    }

    pub fn allow_holster(&self, serial: u16) -> bool {
        let Some(f) = self.instances.get(&serial) else {
            return true;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return true;
        };
        match (&tmpl.archetype, &f.state) {
            (ArchetypeTemplate::Automatic(t), ArchetypeState::Automatic(s)) => s.allow_holster(t),
            (ArchetypeTemplate::Revolver(t), ArchetypeState::Revolver(s)) => s.allow_holster(t),
            (ArchetypeTemplate::Shotgun(t), ArchetypeState::Shotgun(s)) => s.allow_holster(t),
            (ArchetypeTemplate::Disruptor(t), ArchetypeState::Disruptor(s)) => s.allow_holster(t),
            (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) => s.allow_holster(t),
            _ => true,
        }
    }

    pub fn on_before_drop(&self, serial: u16) -> DropAction {
        let Some(f) = self.instances.get(&serial) else {
            return DropAction::SpawnPickup;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return DropAction::SpawnPickup;
        };
        match (&tmpl.archetype, &f.state) {
            (ArchetypeTemplate::Automatic(t), ArchetypeState::Automatic(s)) => s.on_before_drop(t),
            (ArchetypeTemplate::Revolver(t), ArchetypeState::Revolver(s)) => s.on_before_drop(t),
            (ArchetypeTemplate::Shotgun(t), ArchetypeState::Shotgun(s)) => s.on_before_drop(t),
            (ArchetypeTemplate::Disruptor(t), ArchetypeState::Disruptor(s)) => s.on_before_drop(t),
            (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) => s.on_before_drop(t),
            _ => DropAction::SpawnPickup,
        }
    }

    /// `AutosyncModifiersCombiner`: firearm modifiers apply while the item is equipped.
    pub fn mobility_modifiers(&self, serial: u16) -> MobilityModifiers {
        let Some(f) = self.instances.get(&serial) else {
            return MobilityModifiers::default();
        };
        if !f.equipped {
            return MobilityModifiers::default();
        }
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return MobilityModifiers::default();
        };
        let extra = match (&tmpl.archetype, &f.state) {
            (ArchetypeTemplate::Automatic(t), ArchetypeState::Automatic(s)) => s.extra_mobility(t),
            (ArchetypeTemplate::Revolver(t), ArchetypeState::Revolver(s)) => s.extra_mobility(t),
            (ArchetypeTemplate::Shotgun(t), ArchetypeState::Shotgun(s)) => s.extra_mobility(t),
            (ArchetypeTemplate::Disruptor(t), ArchetypeState::Disruptor(s)) => s.extra_mobility(t),
            (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) => s.extra_mobility(t),
            _ => MobilityModifiers::default(),
        };
        f.audio_penalty.mobility_modifiers(
            &tmpl.audio_penalty_tmpl,
            &tmpl.attachment_table,
            f.code,
            extra,
        )
    }

    pub fn hume_provider(&self, serial: u16) -> Option<HumeProvider> {
        let f = self.instances.get(&serial)?;
        if !f.equipped {
            return None;
        }
        let tmpl = self.templates.get(f.item_type)?;
        match (&tmpl.archetype, &f.state) {
            (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) => s.hume_provider(t),
            _ => None,
        }
    }

    /// Attachment codes of every firearm, for `AttachmentCodePackMessage`.
    pub fn codes(&self) -> Vec<(u16, u32)> {
        self.instances.iter().map(|(s, f)| (*s, f.code)).collect()
    }

    pub(crate) fn attachment_code(&self, serial: u16) -> Option<u32> {
        self.instances.get(&serial).map(|firearm| firearm.code)
    }

    /// The new-player sync of every firearm (`ServerOnPlayerConnected`).
    pub fn new_player_sync(&self) -> Vec<(u16, i32, Vec<u8>)> {
        let mut out = Vec::new();
        let mut by_type: HashMap<i32, Vec<(u16, &Firearm)>> = HashMap::new();
        for (s, f) in &self.instances {
            by_type.entry(f.item_type).or_default().push((*s, f));
        }
        for (item_type, list) in by_type {
            let Some(tmpl) = self.templates.get(item_type) else {
                continue;
            };
            match &tmpl.archetype {
                ArchetypeTemplate::Automatic(t) => {
                    let states: Vec<_> = list
                        .iter()
                        .filter_map(|(s, f)| match &f.state {
                            ArchetypeState::Automatic(st) => Some((*s, st)),
                            _ => None,
                        })
                        .collect();
                    automatic::State::new_player_sync_batch(t, item_type, &states, &mut out);
                }
                ArchetypeTemplate::Revolver(t) => {
                    let states: Vec<_> = list
                        .iter()
                        .filter_map(|(s, f)| match &f.state {
                            ArchetypeState::Revolver(st) => Some((*s, st)),
                            _ => None,
                        })
                        .collect();
                    revolver::State::new_player_sync_batch(t, item_type, &states, &mut out);
                }
                ArchetypeTemplate::Shotgun(t) => {
                    let states: Vec<_> = list
                        .iter()
                        .filter_map(|(s, f)| match &f.state {
                            ArchetypeState::Shotgun(st) => Some((*s, st)),
                            _ => None,
                        })
                        .collect();
                    shotgun::State::new_player_sync_batch(t, item_type, &states, &mut out);
                }
                ArchetypeTemplate::Disruptor(t) => {
                    let states: Vec<_> = list
                        .iter()
                        .filter_map(|(s, f)| match &f.state {
                            ArchetypeState::Disruptor(st) => Some((*s, st)),
                            _ => None,
                        })
                        .collect();
                    disruptor::State::new_player_sync_batch(t, item_type, &states, &mut out);
                }
                ArchetypeTemplate::Scp127(t) => {
                    let states: Vec<_> = list
                        .iter()
                        .filter_map(|(s, f)| match &f.state {
                            ArchetypeState::Scp127(st) => Some((*s, st.as_ref())),
                            _ => None,
                        })
                        .collect();
                    scp127::State::new_player_sync_batch(t, item_type, &states, &mut out);
                }
            }
            for (serial, f) in &list {
                f.attachments
                    .new_player_sync(&tmpl.attachment_table, *serial, item_type, &mut out);
                f.inaccuracy
                    .new_player_sync(&tmpl.inaccuracy_tmpl, *serial, item_type, &mut out);
                if f.inspecting
                    && let Some(inspector) = &tmpl.inspector
                {
                    out.push((*serial, item_type, vec![inspector.sync_id, 1]));
                }
            }
        }
        out
    }

    /// `ServerAddItem` / world spawn of a firearm.
    pub fn on_added(
        &mut self,
        serial: u16,
        item_type: i32,
        reason: AddReason,
        preference: u32,
        bank: &mut dyn AmmoBank,
    ) -> Vec<Effect> {
        let Some(tmpl) = self.templates.get(item_type) else {
            return Vec::new();
        };
        let code = match reason {
            AddReason::MapPickup => tmpl
                .attachment_table
                .map_pickup_code(&mut rand::thread_rng()),
            // `ItemAddReason.Scp2536` behaves like the admin/starting reasons: the prefab's
            // default attachment table, validated.
            AddReason::AdminCommand
            | AddReason::StartingItem
            | AddReason::Scp914
            | AddReason::Scp2536 => tmpl.validate_code(preference),
        };
        let mut out = vec![Effect::AttachmentCode(code)];
        let mut attachments = attachments::State::default();
        attachments.on_added(&tmpl.attachment_table, serial, code, &mut out);
        let state = match &tmpl.archetype {
            ArchetypeTemplate::Automatic(t) => {
                ArchetypeState::Automatic(automatic::State::new_added(
                    t,
                    &tmpl.attachment_table,
                    serial,
                    item_type,
                    code,
                    reason,
                    bank,
                    &mut out,
                ))
            }
            ArchetypeTemplate::Revolver(t) => ArchetypeState::Revolver(revolver::State::new_added(
                t,
                &tmpl.attachment_table,
                serial,
                item_type,
                code,
                reason,
                bank,
                &mut out,
            )),
            ArchetypeTemplate::Shotgun(t) => ArchetypeState::Shotgun(shotgun::State::new_added(
                t,
                &tmpl.attachment_table,
                serial,
                item_type,
                code,
                reason,
                bank,
                &mut out,
            )),
            ArchetypeTemplate::Disruptor(t) => {
                ArchetypeState::Disruptor(disruptor::State::new_added(
                    t,
                    &tmpl.attachment_table,
                    serial,
                    item_type,
                    code,
                    reason,
                    bank,
                    &mut out,
                ))
            }
            ArchetypeTemplate::Scp127(t) => {
                ArchetypeState::Scp127(Box::new(scp127::State::new_added(
                    t,
                    &tmpl.attachment_table,
                    serial,
                    item_type,
                    code,
                    reason,
                    bank,
                    &mut out,
                )))
            }
        };
        self.instances.insert(
            serial,
            Firearm {
                item_type,
                code,
                equipped: false,
                personal: matches!(
                    reason,
                    AddReason::StartingItem | AddReason::AdminCommand | AddReason::Scp2536
                ),
                attachments,
                inaccuracy: inaccuracy::State::default(),
                audio_penalty: audio_penalty::State,
                state,
                limited_draw: None,
                inspecting: false,
                inspect_deadline: None,
            },
        );
        // `ReflexSightAttachment.OnAdded`: a non-personal firearm re-announces its reticle.
        if let Some(sync_id) = tmpl.attachment_table.reflex_sight_sync_id
            && !self.instances.get(&serial).is_some_and(|f| f.personal)
            && let Some(value) = self.reflex.get(&serial).copied()
        {
            out.push(Self::reflex_effect(To::OwnerAndSpectators, sync_id, value));
        }
        out
    }

    pub fn on_removed(&mut self, serial: u16) {
        self.instances.remove(&serial);
        self.reflex.remove(&serial);
    }

    /// `ReserveAmmoSync.TryUnpack`: the firearm's `IPrimaryAmmoContainerModule.AmmoType`
    /// (magazine or revolver cylinder; the Particle Disruptor has neither).
    pub fn reserve_ammo_type(&self, serial: u16) -> Option<i32> {
        let firearm = self.instances.get(&serial)?;
        let template = self.templates.get(firearm.item_type)?;
        (!matches!(template.archetype, ArchetypeTemplate::Disruptor(_)))
            .then_some(template.ammo_type)
    }

    /// `ReflexSightAttachment.ModifyValues` / `SendUserPrefs`: a reticle change (workstation
    /// required) or the owner's stored preference (sent once, personal weapons only).
    fn reflex_command(
        &mut self,
        serial: u16,
        personal: bool,
        sync_id: u8,
        r: &mut NetworkReader,
        ctx: &OwnerContext,
    ) -> Vec<Effect> {
        let (Ok(change), Ok(value)) = (r.read_bool(), r.read_u16()) else {
            return Vec::new();
        };
        if r.remaining() != 0 {
            return Vec::new();
        }
        if change {
            if !ctx.near_workstation {
                return Vec::new();
            }
        } else if !personal || self.reflex.contains_key(&serial) {
            return Vec::new();
        }
        self.reflex.insert(serial, value);
        vec![Self::reflex_effect(
            if change {
                To::OwnerAndSpectators
            } else {
                To::Spectators
            },
            sync_id,
            value,
        )]
    }

    /// `ReflexSightAttachment.ServerSendData`: the stored reticle of a serial.
    fn reflex_effect(to: To, sync_id: u8, value: u16) -> Effect {
        let mut w = NetworkWriter::new();
        w.write_u8(sync_id).write_u16(value);
        Effect::Rpc {
            to,
            payload: w.into_bytes(),
        }
    }

    /// `ReflexSightAttachment.SyncData`: the stored reticle of a serial.
    pub fn reflex_value(&self, serial: u16) -> Option<u16> {
        self.reflex.get(&serial).copied()
    }

    /// `(serial, item type, sync id, reticle)` of every firearm with a reflex sight.
    pub fn reflex_entries(&self) -> Vec<(u16, i32, u8, u16)> {
        let mut out = Vec::new();
        for (serial, value) in &self.reflex {
            let Some(f) = self.instances.get(serial) else {
                continue;
            };
            let Some(tmpl) = self.templates.get(f.item_type) else {
                continue;
            };
            if let Some(sync_id) = tmpl.attachment_table.reflex_sight_sync_id {
                out.push((*serial, f.item_type, sync_id, *value));
            }
        }
        out.sort_unstable_by_key(|(serial, _, _, _)| *serial);
        out
    }

    /// `Firearm` subcomponents' `OnRemoved(pickup)`: dropping a firearm resets its flashlight
    /// (`FlashlightAttachment.OnRemoved` sends the enabled state).
    pub(crate) fn prepare_disruptor_drop(&mut self, serial: u16, now: f64) {
        let Some(f) = self.instances.get_mut(&serial) else { return; };
        let Some(tmpl) = self.templates.get(f.item_type) else { return; };
        if let (ArchetypeTemplate::Disruptor(tmpl), ArchetypeState::Disruptor(state)) = (&tmpl.archetype, &mut f.state) {
            state.prepare_ground_drop(tmpl, now);
        }
    }

    pub(crate) fn disruptor_pickup_locked(&self, serial: u16) -> bool {
        self.get(serial).is_some_and(|f| matches!(&f.state, ArchetypeState::Disruptor(state) if state.ground.is_some()))
    }

    pub fn on_pickup_removed(&mut self, serial: u16) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(f) = self.instances.get_mut(&serial) else {
            return out;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return out;
        };
        f.attachments
            .on_removed(&tmpl.attachment_table, serial, &mut out);
        match &mut f.state {
            ArchetypeState::Automatic(state) => state.reset_on_drop(),
            ArchetypeState::Scp127(state) => state.automatic.reset_on_drop(),
            _ => {}
        }
        out
    }

    /// `Scp127MagazineModule.OnRemoved`: the drop pauses regeneration until `now + pause` and
    /// `Scp127GreetingsVoiceTrigger.OnRemoved` bids the owner farewell.
    pub fn on_dropped(&mut self, serial: u16, ctx: &OwnerContext, now: f64) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(f) = self.instances.get_mut(&serial) else {
            return out;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return out;
        };
        if let (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) =
            (&tmpl.archetype, &mut f.state)
        {
            s.on_dropped(t, ctx, now, &mut out);
        }
        out
    }

    /// `Scp127MagazineModule.OnAdded` after a pickup: offline regeneration credit and the
    /// locker timestamp for `Scp127GreetingsVoiceTrigger`.
    pub fn on_picked_up(&mut self, serial: u16, from_locker: bool, now: f64) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(f) = self.instances.get_mut(&serial) else {
            return out;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return out;
        };
        if let (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) =
            (&tmpl.archetype, &mut f.state)
        {
            s.on_picked_up(t, from_locker, now, &mut out);
        }
        out
    }

    /// `Scp127TierManagerModule` and `Scp127VoiceLineManagerModule.OnAdded`: the record and
    /// the voice owner announcement follow each new holder.
    pub fn set_scp127_owner(&mut self, serial: u16, ctx: &OwnerContext) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(f) = self.instances.get_mut(&serial) else {
            return out;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return out;
        };
        if let (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) =
            (&tmpl.archetype, &mut f.state)
        {
            s.set_owner(t, ctx, &mut out);
        }
        out
    }

    /// `Firearm.ApplyAttachmentsCode(code, reValidate: true)`.
    pub fn apply_attachment_code(&mut self, serial: u16, code: u32) -> Option<(i32, u32)> {
        struct EmptyBank;
        impl AmmoBank for EmptyBank {
            fn ammo(&self, _: i32) -> u16 {
                0
            }
            fn add_ammo(&mut self, _: i32, _: i32) {}
        }
        let mut out = Vec::new();
        self.apply_attachment_code_with_bank(serial, code, &mut EmptyBank, &mut out)
    }

    /// `Firearm.ApplyAttachmentsCode(code, reValidate: true)` with reserve-ammo overflow refund
    /// and subcomponent notifications (`Revolver` cylinder / `Magazine` capacity changes).
    pub fn apply_attachment_code_with_bank(
        &mut self,
        serial: u16,
        code: u32,
        bank: &mut dyn AmmoBank,
        out: &mut Vec<Effect>,
    ) -> Option<(i32, u32)> {
        let firearm = self.instances.get_mut(&serial)?;
        let template = self.templates.get(firearm.item_type)?;
        let old_code = firearm.code;
        firearm.code = template.validate_code(code);
        firearm.attachments.on_code_changed(
            &template.attachment_table,
            serial,
            old_code,
            firearm.code,
            out,
        );
        match (&template.archetype, &mut firearm.state) {
            (ArchetypeTemplate::Automatic(t), ArchetypeState::Automatic(s)) => s.on_code_changed(
                t,
                &template.attachment_table,
                serial,
                old_code,
                firearm.code,
                bank,
                out,
            ),
            (ArchetypeTemplate::Revolver(t), ArchetypeState::Revolver(s)) => s.on_code_changed(
                t,
                &template.attachment_table,
                serial,
                old_code,
                firearm.code,
                bank,
                out,
            ),
            (ArchetypeTemplate::Shotgun(t), ArchetypeState::Shotgun(s)) => s.on_code_changed(
                t,
                &template.attachment_table,
                serial,
                old_code,
                firearm.code,
                bank,
                out,
            ),
            (ArchetypeTemplate::Disruptor(t), ArchetypeState::Disruptor(s)) => s.on_code_changed(
                t,
                &template.attachment_table,
                serial,
                old_code,
                firearm.code,
                bank,
                out,
            ),
            (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) => s.on_code_changed(
                t,
                &template.attachment_table,
                serial,
                old_code,
                firearm.code,
                bank,
                out,
            ),
            _ => {}
        }
        Some((firearm.item_type, firearm.code))
    }

    /// Resends the current snapshot when a world pickup is collected into an inventory.
    pub fn resync(&self, serial: u16) -> Vec<Effect> {
        let Some(f) = self.instances.get(&serial) else {
            return Vec::new();
        };
        let Some(t) = self.templates.get(f.item_type) else {
            return Vec::new();
        };
        let mut out = vec![Effect::AttachmentCode(f.code)];
        match (&t.archetype, &f.state) {
            (ArchetypeTemplate::Automatic(tmpl), ArchetypeState::Automatic(s)) => {
                s.resync(tmpl, serial, &mut out);
            }
            (ArchetypeTemplate::Revolver(tmpl), ArchetypeState::Revolver(s)) => {
                s.resync(tmpl, serial, &mut out);
            }
            (ArchetypeTemplate::Shotgun(tmpl), ArchetypeState::Shotgun(s)) => {
                s.resync(tmpl, serial, &mut out);
            }
            (ArchetypeTemplate::Disruptor(tmpl), ArchetypeState::Disruptor(s)) => {
                s.resync(tmpl, serial, &mut out);
            }
            (ArchetypeTemplate::Scp127(tmpl), ArchetypeState::Scp127(s)) => {
                s.resync(tmpl, serial, &mut out);
            }
            _ => {}
        }
        out
    }

    /// The item became the held one (`OnEquipped`).
    pub fn on_equipped(&mut self, serial: u16, now: f64) -> Vec<Effect> {
        self.on_equipped_with_context(serial, &OwnerContext::default(), now)
    }

    pub fn on_equipped_with_context(
        &mut self,
        serial: u16,
        ctx: &OwnerContext,
        now: f64,
    ) -> Vec<Effect> {
        let Some(f) = self.instances.get_mut(&serial) else {
            return Vec::new();
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return Vec::new();
        };
        f.equipped = true;
        let mut out = vec![Effect::AttachmentCode(f.code)];
        f.attachments
            .on_equipped(&tmpl.attachment_table, serial, f.code, &mut out);
        // `ReflexSightAttachment.OnEquipped`: spectators get the reticle of an enabled sight.
        if let Some(sync_id) = tmpl.attachment_table.reflex_sight_sync_id
            && tmpl.attachment_table.is_enabled(f.code, sync_id)
            && let Some(value) = self.reflex.get(&serial).copied()
        {
            out.push(Self::reflex_effect(To::Spectators, sync_id, value));
        }
        f.inaccuracy.on_equipped();
        f.limited_draw = tmpl.limited_draw.as_ref().and_then(|animation| {
            let inputs = DrawInputs {
                table: &tmpl.attachment_table,
                code: f.code,
                chambered: f.chambered(),
                magazine: f.magazine_ammo(),
                cocked: f.cocked(),
            };
            let rates = AnimationRates::for_owner(&tmpl.attachment_table, f.code, ctx);
            animation.prepare(serial, |name| inputs.parameter(name), now, rates)
        });
        match (&tmpl.archetype, &mut f.state) {
            (ArchetypeTemplate::Automatic(t), ArchetypeState::Automatic(s)) => s.on_equipped(
                t,
                &tmpl.attachment_table,
                serial,
                f.code,
                ctx,
                now,
                &mut out,
            ),
            (ArchetypeTemplate::Revolver(t), ArchetypeState::Revolver(s)) => s.on_equipped(
                t,
                &tmpl.attachment_table,
                serial,
                f.code,
                ctx.scp1853_intensity,
                now,
                &mut out,
            ),
            (ArchetypeTemplate::Shotgun(t), ArchetypeState::Shotgun(s)) => s.on_equipped(
                t,
                &tmpl.attachment_table,
                serial,
                f.code,
                ctx,
                now,
                &mut out,
            ),
            (ArchetypeTemplate::Disruptor(t), ArchetypeState::Disruptor(s)) => s.on_equipped(
                t,
                &tmpl.attachment_table,
                serial,
                f.code,
                ctx.scp1853_intensity,
                now,
                &mut out,
            ),
            (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) => s.on_equipped(
                t,
                &tmpl.attachment_table,
                serial,
                f.code,
                ctx,
                now,
                &mut out,
            ),
            _ => {}
        }
        out
    }

    /// `OnHolstered`.
    pub fn on_holstered(&mut self, serial: u16) -> Vec<Effect> {
        struct EmptyBank;
        impl AmmoBank for EmptyBank {
            fn ammo(&self, _: i32) -> u16 {
                0
            }
            fn add_ammo(&mut self, _: i32, _: i32) {}
        }
        self.on_holstered_with_bank(serial, &mut EmptyBank)
    }

    /// `OnHolstered` with the owner's reserve, so a revolver's withheld clip rounds are
    /// refunded (`RevolverClipReloaderModule.OnHolstered`).
    pub fn on_holstered_with_bank(&mut self, serial: u16, bank: &mut dyn AmmoBank) -> Vec<Effect> {
        let Some(f) = self.instances.get_mut(&serial) else {
            return Vec::new();
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return Vec::new();
        };
        f.equipped = false;
        f.limited_draw = None;
        let mut out = Vec::new();
        if let Some(inspector) = &tmpl.inspector {
            f.inspecting = false;
            f.inspect_deadline = None;
            out.push(Effect::Rpc {
                to: To::All,
                payload: vec![inspector.sync_id, 0],
            });
        }
        f.attachments
            .on_holstered(&tmpl.attachment_table, serial, &mut out);
        f.inaccuracy.on_holstered(&tmpl.inaccuracy_tmpl, &mut out);
        match (&tmpl.archetype, &mut f.state) {
            (ArchetypeTemplate::Automatic(t), ArchetypeState::Automatic(s)) => {
                s.on_holstered(t, serial, &mut out);
            }
            (ArchetypeTemplate::Revolver(t), ArchetypeState::Revolver(s)) => {
                s.on_holstered(t, serial, &mut out);
                s.refund_withheld(t, bank, &mut out);
            }
            (ArchetypeTemplate::Shotgun(t), ArchetypeState::Shotgun(s)) => {
                s.on_holstered(t, serial, &mut out);
            }
            (ArchetypeTemplate::Disruptor(t), ArchetypeState::Disruptor(s)) => {
                s.on_holstered(t, serial, &mut out);
            }
            (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) => {
                s.on_holstered(t, serial, &mut out);
            }
            _ => {}
        }
        out
    }

    /// `ModularAutosyncItem.ServerProcessCmd` (only while held).
    pub fn on_command(
        &mut self,
        serial: u16,
        payload: &[u8],
        bank: &mut dyn AmmoBank,
        now: f64,
    ) -> Result<Vec<Effect>, ReadError> {
        self.on_command_with_context(serial, payload, bank, &OwnerContext::default(), now)
    }

    pub fn on_command_with_context(
        &mut self,
        serial: u16,
        payload: &[u8],
        bank: &mut dyn AmmoBank,
        ctx: &OwnerContext,
        now: f64,
    ) -> Result<Vec<Effect>, ReadError> {
        let mut r = NetworkReader::new(payload);
        let sync_id = r.read_u8()?;
        // `ReflexSightAttachment.AllowCmdsWhileHolstered`: its command is accepted even when the
        // firearm is not held.
        let Some(item_type) = self.instances.get(&serial).map(|f| f.item_type) else {
            return Ok(Vec::new());
        };
        let reflex_id = self
            .templates
            .get(item_type)
            .and_then(|t| t.attachment_table.reflex_sight_sync_id);
        if reflex_id == Some(sync_id) {
            let personal = self.instances.get(&serial).is_some_and(|f| f.personal);
            return Ok(self.reflex_command(serial, personal, sync_id, &mut r, ctx));
        }
        let Some(f) = self.instances.get_mut(&serial) else {
            return Ok(Vec::new());
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return Ok(Vec::new());
        };
        if !f.equipped {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        if let Some(inspector) = &tmpl.inspector
            && inspector.sync_id == sync_id
        {
            if r.remaining() != 0 {
                return Err(ReadError::InvalidData("trailing firearm inspect"));
            }
            if !f.inspecting
                && !f.busy()
                && f.inaccuracy.ads_amount() == 0.0
                && !ctx.item_usage_blocked
            {
                let inputs = DrawInputs {
                    table: &tmpl.attachment_table,
                    code: f.code,
                    chambered: f.chambered(),
                    magazine: f.magazine_ammo(),
                    cocked: f.cocked(),
                };
                let magazine_inserted = match &f.state {
                    ArchetypeState::Automatic(state) => Some(state.magazine > 0),
                    ArchetypeState::Scp127(state) => Some(state.automatic.magazine > 0),
                    _ => None,
                };
                f.inspect_deadline = inspector
                    .duration(|name| match name {
                        "RoleId" => Some(f32::from(ctx.role)),
                        "IsMagInserted" => {
                            magazine_inserted.map(|value| f32::from(u8::from(value)))
                        }
                        _ => inputs.parameter(name),
                    })
                    .map(|duration| now + duration);
                f.inspecting = true;
                out.push(Effect::Rpc {
                    to: To::All,
                    payload: vec![sync_id, 1],
                });
            }
            return Ok(out);
        }
        if f.attachments.on_command(
            &tmpl.attachment_table,
            serial,
            f.code,
            sync_id,
            &mut r,
            now,
            ctx.item_usage_blocked,
            &mut out,
        )? {
            return Ok(out);
        }
        if f.inaccuracy
            .on_command(&tmpl.inaccuracy_tmpl, sync_id, &mut r)?
        {
            return Ok(out);
        }
        match (&tmpl.archetype, &mut f.state) {
            (ArchetypeTemplate::Automatic(t), ArchetypeState::Automatic(s)) => {
                s.on_command(
                    t,
                    &tmpl.attachment_table,
                    &tmpl.inaccuracy_tmpl,
                    &mut f.inaccuracy,
                    &tmpl.audio_penalty_tmpl,
                    &mut f.audio_penalty,
                    serial,
                    f.item_type,
                    f.code,
                    sync_id,
                    &mut r,
                    bank,
                    ctx,
                    now,
                    &mut out,
                )?;
            }
            (ArchetypeTemplate::Revolver(t), ArchetypeState::Revolver(s)) => {
                s.on_command(
                    t,
                    &tmpl.attachment_table,
                    &tmpl.inaccuracy_tmpl,
                    &mut f.inaccuracy,
                    &tmpl.audio_penalty_tmpl,
                    &mut f.audio_penalty,
                    serial,
                    f.item_type,
                    f.code,
                    sync_id,
                    &mut r,
                    bank,
                    ctx,
                    now,
                    &mut out,
                )?;
            }
            (ArchetypeTemplate::Shotgun(t), ArchetypeState::Shotgun(s)) => {
                s.on_command(
                    t,
                    &tmpl.attachment_table,
                    &tmpl.inaccuracy_tmpl,
                    &mut f.inaccuracy,
                    &tmpl.audio_penalty_tmpl,
                    &mut f.audio_penalty,
                    serial,
                    f.item_type,
                    f.code,
                    sync_id,
                    &mut r,
                    bank,
                    ctx,
                    now,
                    &mut out,
                )?;
            }
            (ArchetypeTemplate::Disruptor(t), ArchetypeState::Disruptor(s)) => {
                s.on_command(
                    t,
                    &tmpl.attachment_table,
                    &tmpl.inaccuracy_tmpl,
                    &mut f.inaccuracy,
                    &tmpl.audio_penalty_tmpl,
                    &mut f.audio_penalty,
                    serial,
                    f.item_type,
                    f.code,
                    sync_id,
                    &mut r,
                    bank,
                    ctx,
                    now,
                    &mut out,
                )?;
            }
            (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) => {
                s.on_command(
                    t,
                    &tmpl.attachment_table,
                    &tmpl.inaccuracy_tmpl,
                    &mut f.inaccuracy,
                    &tmpl.audio_penalty_tmpl,
                    &mut f.audio_penalty,
                    serial,
                    f.item_type,
                    f.code,
                    sync_id,
                    &mut r,
                    bank,
                    ctx,
                    now,
                    &mut out,
                )?;
            }
            _ => {}
        }
        Ok(out)
    }

    /// The frame update of a held firearm (`EquipUpdate`).
    pub fn update(&mut self, serial: u16, bank: &mut dyn AmmoBank, now: f64) -> Vec<Effect> {
        self.update_with_context(serial, bank, &OwnerContext::default(), now)
    }

    pub fn update_with_context(
        &mut self,
        serial: u16,
        bank: &mut dyn AmmoBank,
        ctx: &OwnerContext,
        now: f64,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        self.update_with_context_into(serial, bank, ctx, now, &mut out);
        out
    }

    /// `EquipUpdate`, appending to a caller-owned scratch instead of allocating a `Vec` per call.
    /// `out` must be empty; it is appended to. `f.equipped == false` appends nothing.
    pub fn update_with_context_into(
        &mut self,
        serial: u16,
        bank: &mut dyn AmmoBank,
        ctx: &OwnerContext,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        let Some(f) = self.instances.get_mut(&serial) else {
            return;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return;
        };
        if !f.equipped {
            return;
        }
        if f.inspecting
            && (f.busy()
                || f.inaccuracy.ads_amount() > 0.0
                || ctx.item_usage_blocked
                || f.inspect_deadline.is_some_and(|deadline| now >= deadline))
        {
            f.inspecting = false;
            f.inspect_deadline = None;
            if let Some(inspector) = &tmpl.inspector {
                out.push(Effect::Rpc {
                    to: To::All,
                    payload: vec![inspector.sync_id, 0],
                });
            }
        }
        // `LinearAdsModule.AllowAds`: only the reloader/roulette jobs block aiming, not
        // the shot cooldown or the cocking animation.
        let ads_blocking = f.ads_blocking();
        if let Some(animation) = &mut f.limited_draw {
            let rates = AnimationRates::for_owner(&tmpl.attachment_table, f.code, ctx);
            let ready = animation.advance(now, rates) && !ads_blocking;
            f.inaccuracy.equip_update(
                &tmpl.inaccuracy_tmpl,
                tmpl.attachment_table
                    .value_for_owner(f.code, param::ADS_SPEED_MULTIPLIER, ctx),
                ready,
                now,
                out,
            );
        }
        match (&tmpl.archetype, &mut f.state) {
            (ArchetypeTemplate::Automatic(t), ArchetypeState::Automatic(s)) => s.equip_update(
                t,
                &tmpl.attachment_table,
                &tmpl.inaccuracy_tmpl,
                &mut f.inaccuracy,
                &tmpl.audio_penalty_tmpl,
                &mut f.audio_penalty,
                serial,
                f.item_type,
                f.code,
                bank,
                ctx,
                now,
                out,
            ),
            (ArchetypeTemplate::Revolver(t), ArchetypeState::Revolver(s)) => s.equip_update(
                t,
                &tmpl.attachment_table,
                &tmpl.inaccuracy_tmpl,
                &mut f.inaccuracy,
                &tmpl.audio_penalty_tmpl,
                &mut f.audio_penalty,
                serial,
                f.item_type,
                f.code,
                bank,
                ctx,
                now,
                out,
            ),
            (ArchetypeTemplate::Shotgun(t), ArchetypeState::Shotgun(s)) => s.equip_update(
                t,
                &tmpl.attachment_table,
                &tmpl.inaccuracy_tmpl,
                &mut f.inaccuracy,
                &tmpl.audio_penalty_tmpl,
                &mut f.audio_penalty,
                serial,
                f.item_type,
                f.code,
                bank,
                ctx,
                now,
                out,
            ),
            (ArchetypeTemplate::Disruptor(t), ArchetypeState::Disruptor(s)) => s.equip_update(
                t,
                &tmpl.attachment_table,
                &tmpl.inaccuracy_tmpl,
                &mut f.inaccuracy,
                &tmpl.audio_penalty_tmpl,
                &mut f.audio_penalty,
                serial,
                f.item_type,
                f.code,
                bank,
                ctx,
                now,
                out,
            ),
            (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) => s.equip_update(
                t,
                &tmpl.attachment_table,
                &tmpl.inaccuracy_tmpl,
                &mut f.inaccuracy,
                &tmpl.audio_penalty_tmpl,
                &mut f.audio_penalty,
                serial,
                f.item_type,
                f.code,
                bank,
                ctx,
                now,
                out,
            ),
            _ => {}
        }
    }

    /// `AlwaysUpdate` across all firearm instances (including holstered and world pickups, e.g.
    /// `GunSCP127` passive regeneration & voice lines).
    pub fn always_update_instance(
        &mut self,
        serial: u16,
        ctx: &OwnerContext,
        dt: f32,
        now: f64,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        self.always_update_into(serial, ctx, dt, now, &mut out);
        out
    }

    /// Whether [`Self::always_update_instance`] can produce effects or mutate state for `serial`.
    /// `AlwaysUpdate` is a no-op for every archetype except SCP-127, plus `SubsequentShots`
    /// inaccuracy decay on burst-capable weapons; serials without a template do nothing. Lets the
    /// per-tick caller skip no-op serials without changing emission order or output.
    pub fn always_update_needed(&self, serial: u16) -> bool {
        let Some(f) = self.instances.get(&serial) else {
            return false;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return false;
        };
        matches!(tmpl.archetype, ArchetypeTemplate::Scp127(_))
            || inaccuracy::State::has_burst(&tmpl.inaccuracy_tmpl)
    }

    /// Fills `out` with the sorted serials for which [`Self::always_update_needed`] holds,
    /// reusing its capacity. Ordering matches [`Self::serials_into`] restricted to working serials.
    pub fn always_update_serials_into(&self, out: &mut Vec<u16>) {
        out.clear();
        out.extend(
            self.instances
                .keys()
                .copied()
                .filter(|&serial| self.always_update_needed(serial)),
        );
        out.sort_unstable();
    }

    /// `AlwaysUpdate`, appending to a caller-owned scratch instead of allocating a `Vec` per call.
    /// Emits nothing and mutates nothing for serials where [`Self::always_update_needed`] is false.
    pub fn always_update_into(
        &mut self,
        serial: u16,
        ctx: &OwnerContext,
        dt: f32,
        now: f64,
        out: &mut Vec<Effect>,
    ) {
        let Some(f) = self.instances.get_mut(&serial) else {
            return;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return;
        };
        f.inaccuracy.update_burst(&tmpl.inaccuracy_tmpl, dt);
        match (&tmpl.archetype, &mut f.state) {
            (ArchetypeTemplate::Automatic(t), ArchetypeState::Automatic(s)) => s.always_update(
                t,
                &tmpl.attachment_table,
                serial,
                f.item_type,
                f.code,
                f.equipped,
                ctx,
                dt,
                now,
                out,
            ),
            (ArchetypeTemplate::Revolver(t), ArchetypeState::Revolver(s)) => s.always_update(
                t,
                &tmpl.attachment_table,
                serial,
                f.item_type,
                f.code,
                f.equipped,
                ctx,
                dt,
                now,
                out,
            ),
            (ArchetypeTemplate::Shotgun(t), ArchetypeState::Shotgun(s)) => s.always_update(
                t,
                &tmpl.attachment_table,
                serial,
                f.item_type,
                f.code,
                f.equipped,
                ctx,
                dt,
                now,
                out,
            ),
            (ArchetypeTemplate::Disruptor(t), ArchetypeState::Disruptor(s)) => s.always_update(
                t,
                &tmpl.attachment_table,
                serial,
                f.item_type,
                f.code,
                f.equipped,
                ctx,
                dt,
                now,
                out,
            ),
            (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) => s.always_update(
                t,
                &tmpl.attachment_table,
                serial,
                f.item_type,
                f.code,
                f.equipped,
                ctx,
                dt,
                now,
                out,
            ),
            _ => {}
        }
    }

    pub fn on_owner_dying(&mut self, serial: u16, ctx: &OwnerContext, now: f64) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(f) = self.instances.get_mut(&serial) else {
            return out;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return out;
        };
        if let (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) =
            (&tmpl.archetype, &mut f.state)
        {
            s.on_owner_dying(t, serial, ctx, now, &mut out);
        }
        out
    }

    /// `Scp127TierManagerModule.OnAnyPlayerDied`: remove the victim's record from every
    /// instance, including guns they owned earlier but do not have in their hands now, and
    /// send the Tier1/0 stats RPC for each record that existed.
    pub fn scp127_on_player_died(&mut self, net_id: u32) -> Vec<(u16, i32, Effect)> {
        let mut out = Vec::new();
        for (&serial, f) in &mut self.instances {
            let ArchetypeState::Scp127(s) = &mut f.state else {
                continue;
            };
            if !s.forget_owner(net_id) {
                continue;
            }
            let Some(ArchetypeTemplate::Scp127(t)) =
                self.templates.get(f.item_type).map(|t| &t.archetype)
            else {
                continue;
            };
            out.push((
                serial,
                f.item_type,
                t.stats_rpc(serial, net_id, scp127::tier::TIER1, 0.0),
            ));
        }
        out
    }

    pub fn on_target_damaged(
        &mut self,
        serial: u16,
        attacker: &OwnerContext,
        victim_role: i8,
        health_dealt: f32,
        hume_dealt: f32,
        now: f64,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(f) = self.instances.get_mut(&serial) else {
            return out;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return out;
        };
        if let (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) =
            (&tmpl.archetype, &mut f.state)
        {
            s.on_target_damaged(
                t,
                serial,
                attacker,
                victim_role,
                health_dealt,
                hume_dealt,
                now,
                &mut out,
            );
        }
        out
    }

    pub fn on_target_killed(
        &mut self,
        serial: u16,
        killer: &OwnerContext,
        victim_role: i8,
        now: f64,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(f) = self.instances.get_mut(&serial) else {
            return out;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return out;
        };
        if let (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) =
            (&tmpl.archetype, &mut f.state)
        {
            s.on_target_killed(t, serial, killer, victim_role, now, &mut out);
        }
        out
    }

    /// SCP-127 instances that can react to a CASSIE announcement.
    pub fn scp127_serials(&self) -> Vec<u16> {
        self.instances
            .iter()
            .filter(|(_, f)| matches!(f.state, ArchetypeState::Scp127(_)))
            .map(|(&serial, _)| serial)
            .collect()
    }

    /// `Scp127SpawnWaveVoiceTrigger` / `Scp127TerminationCommentaryVoiceTrigger`.
    pub fn on_cassie_finished(
        &mut self,
        serial: u16,
        event: CassieFinished,
        ctx: &OwnerContext,
        now: f64,
    ) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(f) = self.instances.get_mut(&serial) else {
            return out;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return out;
        };
        if let (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) =
            (&tmpl.archetype, &mut f.state)
        {
            match event {
                CassieFinished::Wave(faction) => s.on_cassie_wave(t, ctx, faction, now, &mut out),
                CassieFinished::Termination(role) => {
                    s.on_cassie_termination(t, ctx, role, now, &mut out)
                }
            }
        }
        out
    }

    /// `Scp127VoiceLineManagerModule.ServerOnPlayerConnected` for one instance.
    pub fn scp127_late_join_rpc(&self, serial: u16) -> Option<Effect> {
        let f = self.instances.get(&serial)?;
        let tmpl = self.templates.get(f.item_type)?;
        if let (ArchetypeTemplate::Scp127(t), ArchetypeState::Scp127(s)) =
            (&tmpl.archetype, &f.state)
        {
            s.voice_late_join_rpc(t)
        } else {
            None
        }
    }

    /// The player id announced by an instance's voice manager (0 before registration).
    pub fn scp127_registered_player_id(&self, serial: u16) -> Option<i32> {
        let f = self.instances.get(&serial)?;
        if let ArchetypeState::Scp127(s) = &f.state {
            Some(s.voice_registered_player_id())
        } else {
            None
        }
    }

    /// `ReferenceHub.OnBeforePlayerDestroyed` and `Scp127TierManagerModule.OnPlayerRemoved`:
    /// forget a departing friend and drop their tier record from every instance. The original
    /// does not send a stats RPC on disconnect, so this only mutates server state.
    pub fn scp127_clear_player(&mut self, net_id: u32) {
        for f in self.instances.values_mut() {
            if let ArchetypeState::Scp127(s) = &mut f.state {
                s.voice_clear_player(net_id);
                s.forget_owner(net_id);
            }
        }
    }

    pub fn on_scp914_recharge(&mut self, serial: u16) -> Vec<Effect> {
        let mut out = Vec::new();
        let Some(f) = self.instances.get_mut(&serial) else {
            return out;
        };
        let Some(tmpl) = self.templates.get(f.item_type) else {
            return out;
        };
        if let (ArchetypeTemplate::Disruptor(t), ArchetypeState::Disruptor(s)) =
            (&tmpl.archetype, &mut f.state)
        {
            s.on_scp914_recharge(t, &tmpl.attachment_table, serial, f.code, &mut out);
        }
        out
    }

    pub(crate) fn scp914_ammo(&self, serial: u16) -> Option<(i32, u16)> {
        let firearm = self.get(serial)?;
        let template = self.templates.get(firearm.item_type)?;
        // `ModulesUtils.GetTotalStoredAmmo` sums `IAmmoContainerModule` stored ammo: for
        // the revolver that is the cylinder alone (already counted by `magazine_ammo`),
        // so adding `chambered` (chamber 0 live) would double-count one round.
        let amount = match &firearm.state {
            ArchetypeState::Revolver(_) => firearm.magazine_ammo(),
            _ => firearm.magazine_ammo() + firearm.chambered(),
        };
        Some((template.ammo_type, u16::try_from(amount).ok()?))
    }

    pub(crate) fn scp914_reroll(&mut self, serial: u16) -> Option<(u32, Effect)> {
        let firearm = self.instances.get_mut(&serial)?;
        let template = self.templates.get(firearm.item_type)?;
        // AttachmentCodeSync.ServerSetCode changes the serial's code without unloading it.
        firearm.code = template
            .attachment_table
            .random_code(&mut rand::thread_rng());
        Some((firearm.code, Effect::AttachmentCode(firearm.code)))
    }
}

/// `AutosyncMessage`: serial, item type, length (a byte, 255 + ushort beyond) and the bytes.
pub fn write_autosync(w: &mut NetworkWriter, serial: u16, item_type: i32, payload: &[u8]) {
    w.write_u16(serial).write_u8(item_type as u8);
    let n = payload.len();
    if n < 255 {
        w.write_u8(n as u8);
    } else {
        w.write_u8(255).write_u16((n - 255) as u16);
    }
    w.write_bytes(payload);
}

/// Reads an `AutosyncMessage`: (serial, item type, payload).
pub fn read_autosync(payload: &[u8]) -> Result<(u16, i32, Vec<u8>), ReadError> {
    let mut r = NetworkReader::new(payload);
    let serial = r.read_u16()?;
    let item_type = r.read_u8()? as i32;
    let mut n = r.read_u8()? as usize;
    if n == 255 {
        n += r.read_u16()? as usize;
    }
    let data = r.read_bytes(n)?.to_vec();
    if r.remaining() != 0 {
        return Err(ReadError::InvalidData("trailing autosync message"));
    }
    Ok((serial, item_type, data))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::waypoints::RelativePosition;
    use animator::{Op, Sequence};
    use attachments::{Attachment, ImpactEffects};

    struct Bank(HashMap<i32, u16>);

    impl AmmoBank for Bank {
        fn ammo(&self, t: i32) -> u16 {
            self.0.get(&t).copied().unwrap_or(0)
        }
        fn add_ammo(&mut self, t: i32, delta: i32) {
            let v = self.0.entry(t).or_default();
            *v = (*v as i32 + delta).clamp(0, u16::MAX as i32) as u16;
        }
    }

    fn template() -> FirearmTemplate {
        let ev = |t: f32, op| (t, op);
        FirearmTemplate {
            item_type: 23,
            ammo_type: 29,
            damage: 22.3,
            penetration: 0.45,
            full_damage_distance: 20.0,
            falloff_distance: 110.0,
            inaccuracy: 0.1,
            attachment_table: AttachmentTable {
                base_weight: 2.0,
                base_length: 15.0,
                attachments: vec![
                    Attachment {
                        id: -1,
                        name_id: 1,
                        slot: 0,
                        weight: 0.2,
                        length: 1.0,
                        params: vec![(param::MAGAZINE_CAPACITY_MODIFIER, 10.0)],
                    },
                    Attachment {
                        id: -2,
                        name_id: 2,
                        slot: 0,
                        weight: 0.5,
                        length: 2.0,
                        params: vec![(param::DAMAGE_MULTIPLIER, 1.1)],
                    },
                    Attachment {
                        id: -3,
                        name_id: 3,
                        slot: 1,
                        weight: 0.1,
                        length: 0.5,
                        params: vec![],
                    },
                ],
                blacklisted_names: Vec::new(),
                impacts: Some(ImpactEffects {
                    sync_id: 8,
                    base: ImpactSettings {
                        bullethole: 1,
                        glass_crack: 4,
                        disable_bleeding: false,
                        tracer: true,
                    },
                    overrides: vec![(
                        -2,
                        ImpactSettings {
                            bullethole: 3,
                            glass_crack: 4,
                            disable_bleeding: false,
                            tracer: true,
                        },
                    )],
                }),
                flashlight_sync_id: None,
                reflex_sight_sync_id: None,
                night_vision_scope_sync_id: None,
                attachment_sync_ids: vec![0, 1, 2],
            },
            inaccuracy_tmpl: inaccuracy::Template::default(),
            audio_penalty_tmpl: audio_penalty::Template::default(),
            limited_draw: None,
            inspector: None,
            archetype: ArchetypeTemplate::Automatic(automatic::Template {
                action: 0,
                fire_rate: 10.0,
                chamber_size: 1,
                open_bolt: false,
                mag_locks_bolt: false,
                magazine: 1,
                capacity: 30,
                ammo_type: 29,
                fixed_magazine: false,
                reloader: 2,
                randomize: false,
                damage: 22.3,
                penetration: 0.45,
                full_damage_distance: 20.0,
                falloff_distance: 110.0,
                inaccuracy: 0.1,
                barrels: None,
                magazine_clutter: Vec::new(),
                reload_tactical: Some(Sequence {
                    events: vec![
                        ev(0.5, Op::RemoveMagazine),
                        ev(1.0, Op::InsertMagazine),
                        ev(2.0, Op::Stop),
                    ],
                    length: 3.0,
                    loop_clip: false,
                }),
                reload_empty: Some(Sequence {
                    events: vec![
                        ev(0.5, Op::RemoveMagazine),
                        ev(1.0, Op::InsertMagazine),
                        ev(1.5, Op::CycleAction),
                    ],
                    length: 3.0,
                    loop_clip: false,
                }),
                reload_selector: None,
                charge_after_uncocked_reload: false,
                unload: Some(Sequence {
                    events: vec![ev(0.5, Op::RemoveMagazine), ev(1.0, Op::UnloadChambered)],
                    length: 2.0,
                    loop_clip: false,
                }),
                load: Some(Sequence {
                    events: vec![ev(1.0, Op::InsertMagazine), ev(1.5, Op::Stop)],
                    length: 2.0,
                    loop_clip: false,
                }),
                load_chamber: None,
                chamber: Some(Sequence {
                    events: vec![ev(0.5, Op::CycleAction), ev(1.0, Op::Stop)],
                    length: 1.5,
                    loop_clip: false,
                }),
                pickup: Some(Sequence {
                    events: vec![ev(0.6, Op::CycleAction), ev(1.1, Op::Equip)],
                    length: 1.6,
                    loop_clip: false,
                }),
                draw: None,
                audio: None,
                dry_fire_clip: None,
                burn: None,
            }),
        }
    }

    fn shoot_cmd() -> Vec<u8> {
        let mut w = NetworkWriter::new();
        w.write_u8(0).write_u8(0).write_u8(29).write_u8(0);
        RelativePosition::NONE.write(&mut w);
        for c in [0.0f32, 0.0, 0.0, 1.0] {
            w.write_f32(c);
        }
        w.write_u8(0);
        RelativePosition::NONE.write(&mut w);
        w.into_bytes()
    }

    #[test]
    fn attachments_codes_and_values() {
        let t = template();
        assert_eq!(t.validate_code(0), 0b101);
        assert_eq!(t.validate_code(0b011), 0b101);
        assert_eq!(t.validate_code(0b010), 0b110);
        assert_eq!(t.ammo_max(0b101), 40);
        assert!((t.attachments_value(0b110, param::DAMAGE_MULTIPLIER) - 1.1).abs() < 1e-6);
        assert!((t.total_weight_kg(0b101) - 2.3).abs() < 1e-6);
        assert!((t.total_weight_kg(0b110) - 2.6).abs() < 1e-6);
        assert_eq!(t.impact_effects(0b101).unwrap().1, None);
        let (sync_id, over, settings) = t.impact_effects(0b110).unwrap();
        assert_eq!((sync_id, over, settings.bullethole), (8, Some(0), 3));
    }

    #[test]
    fn holstering_a_firearm_removes_its_mobility_penalty_each_time() {
        let mut template = template();
        let source = serde_json::from_value(serde_json::json!({"subcomponents": [{
            "script": "InventorySystem.Items.Firearms.Modules.MovementPenaltyModule",
            "fields": {
                "MinSprintPenaltyPercent": 5.0,
                "MaxSprintPenaltyPercent": 10.0,
                "MinStaminaPenaltyPercent": 10.0,
                "MaxStaminaPenaltyPercent": 25.0
            }
        }]}))
        .unwrap();
        template.audio_penalty_tmpl =
            audio_penalty::Template::parse(&source, &template.attachment_table);
        let item_type = template.item_type;
        let mut firearms = Firearms::new(FirearmTemplates {
            templates: [(item_type, template)].into(),
        });
        let serial = 5;
        let mut bank = Bank(HashMap::new());
        firearms.on_added(serial, item_type, AddReason::AdminCommand, 0b110, &mut bank);
        assert_eq!(
            firearms.mobility_modifiers(serial),
            MobilityModifiers::default()
        );
        for now in [1.0, 2.0, 3.0] {
            firearms.on_equipped(serial, now);
            let modifiers = firearms.mobility_modifiers(serial);
            assert!((modifiers.sprint_speed_multiplier - 0.9).abs() < 1e-6);
            assert!((modifiers.stamina_usage_multiplier - 1.25).abs() < 1e-6);
            firearms.on_holstered(serial);
            assert_eq!(
                firearms.mobility_modifiers(serial),
                MobilityModifiers::default()
            );
        }
    }

    #[test]
    fn workstation_attachment_code_is_revalidated_before_becoming_state() {
        let mut fa = Firearms::new(FirearmTemplates {
            templates: [(23, template())].into(),
        });
        let mut bank = Bank([(29, 70u16)].into());
        fa.on_added(5, 23, AddReason::StartingItem, 0b101, &mut bank);
        assert_eq!(fa.apply_attachment_code(5, 0b011), Some((23, 0b101)));
        assert_eq!(fa.get(5).unwrap().code, 0b101);
        assert_eq!(fa.apply_attachment_code(99, 0b110), None);
    }

    #[test]
    fn open_bolt_shot_sends_the_updated_magazine_to_all_clients() {
        let mut template = template();
        let ArchetypeTemplate::Automatic(ref mut automatic) = template.archetype else {
            panic!("expected automatic firearm");
        };
        automatic.open_bolt = true;
        let mut firearms = Firearms::new(FirearmTemplates {
            templates: [(23, template)].into(),
        });
        let mut bank = Bank(HashMap::new());
        firearms.on_added(5, 23, AddReason::AdminCommand, 0b110, &mut bank);
        firearms.on_equipped(5, 0.0);
        firearms.update(5, &mut bank, 1.0);
        assert!(firearms.get(5).unwrap().cocked());
        let before = firearms.get(5).unwrap().magazine_ammo();
        firearms
            .on_command(5, &shoot_cmd(), &mut bank, 2.0)
            .unwrap();
        let effects = firearms.update(5, &mut bank, 2.0);
        assert!(effects.iter().any(|e| matches!(e, Effect::Shot(_))));
        assert_eq!(firearms.get(5).unwrap().magazine_ammo(), before - 1);
        let mut expected = NetworkWriter::new();
        expected.write_u8(1).write_u16(5).write_i32(before);
        assert!(effects.iter().any(|e| matches!(e, Effect::Rpc { to: To::All, payload } if payload == expected.as_bytes())), "missing magazine update: {effects:?}");
    }

    #[test]
    fn load_cock_shoot_reload() {
        let mut fa = Firearms::new(FirearmTemplates {
            templates: [(23, template())].into(),
        });
        let mut bank = Bank([(29, 70u16)].into());
        let out = fa.on_added(5, 23, AddReason::StartingItem, 0b110, &mut bank);
        assert!(
            out.iter()
                .any(|e| matches!(e, Effect::AttachmentCode(0b110)))
        );
        assert_eq!(fa.get(5).unwrap().magazine_ammo(), 30);
        assert_eq!(bank.ammo(29), 40);
        fa.on_equipped(5, 0.0);
        fa.update(5, &mut bank, 0.3);
        assert!(!fa.get(5).unwrap().cocked());
        fa.update(5, &mut bank, 0.7);
        let f = fa.get(5).unwrap();
        assert!(f.cocked() && f.chambered() == 1 && f.magazine_ammo() == 29);
        fa.on_command(5, &shoot_cmd(), &mut bank, 1.0).unwrap();
        fa.on_command(5, &shoot_cmd(), &mut bank, 1.0).unwrap();
        let out = fa.update(5, &mut bank, 1.0);
        let shots = out.iter().filter(|e| matches!(e, Effect::Shot(_))).count();
        assert_eq!(shots, 1);
        assert!(
            fa.update(5, &mut bank, 1.05)
                .iter()
                .all(|e| !matches!(e, Effect::Shot(_)))
        );
        let out = fa.update(5, &mut bank, 1.11);
        assert_eq!(
            out.iter().filter(|e| matches!(e, Effect::Shot(_))).count(),
            1
        );
        assert_eq!(fa.get(5).unwrap().magazine_ammo(), 27);
        // Advance the automatic rate limiter before requesting the next action.
        fa.update(5, &mut bank, 2.0);
        let mut reload = NetworkWriter::new();
        reload.write_u8(2).write_u8(0);
        fa.on_command(5, reload.as_bytes(), &mut bank, 2.0).unwrap();
        assert!(fa.get(5).unwrap().busy());
        fa.update(5, &mut bank, 2.6);
        assert_eq!(bank.ammo(29), 67);
        fa.update(5, &mut bank, 3.1);
        assert_eq!(fa.get(5).unwrap().magazine_ammo(), 30);
        assert_eq!(bank.ammo(29), 37);
        let out = fa.update(5, &mut bank, 4.1);
        assert!(!fa.get(5).unwrap().busy());
        assert!(
            out.iter()
                .any(|e| matches!(e, Effect::Rpc { payload, .. } if payload == &[2, 2]))
        );
    }

    #[test]
    fn unload_then_reload_chambers() {
        let mut fa = Firearms::new(FirearmTemplates {
            templates: [(23, template())].into(),
        });
        let mut bank = Bank([(29, 70u16)].into());
        fa.on_added(5, 23, AddReason::StartingItem, 0b110, &mut bank);
        fa.on_equipped(5, 0.0);
        fa.update(5, &mut bank, 1.0);
        assert!(fa.get(5).unwrap().cocked());
        let cmd = |header: u8| vec![2u8, header];
        fa.on_command(5, &cmd(1), &mut bank, 2.0).unwrap();
        fa.update(5, &mut bank, 4.5);
        let f = fa.get(5).unwrap();
        assert!(!f.busy() && f.chambered() == 0 && f.cocked());
        assert_eq!(bank.ammo(29), 70);
        let mut rpcs = fa.on_command(5, &cmd(0), &mut bank, 5.0).unwrap();
        let mut t = 5.0;
        while t < 9.0 {
            t += 0.1;
            rpcs.extend(fa.update(5, &mut bank, t));
        }
        let reloader: Vec<_> = rpcs
            .iter()
            .filter_map(|e| match e {
                Effect::Rpc { payload, .. } if payload[0] == 2 => Some(payload[1]),
                _ => None,
            })
            .collect();
        assert_eq!(reloader, vec![0, 2], "one reload, one stop");
        let f = fa.get(5).unwrap();
        assert!(f.chambered() == 1 && f.magazine_ammo() == 29 && !f.busy());
        fa.on_command(5, &shoot_cmd(), &mut bank, 9.0).unwrap();
        let out = fa.update(5, &mut bank, 9.0);
        assert!(out.iter().any(|e| matches!(e, Effect::Shot(_))));
    }

    #[test]
    fn autosync_round_trip() {
        let mut w = NetworkWriter::new();
        write_autosync(&mut w, 7, 23, &[1, 2, 3]);
        assert_eq!(w.as_bytes(), &[7, 0, 23, 3, 1, 2, 3]);
        assert_eq!(read_autosync(w.as_bytes()).unwrap(), (7, 23, vec![1, 2, 3]));
        let mut trailing = w.into_bytes();
        trailing.push(0);
        assert!(read_autosync(&trailing).is_err());
    }

    /// `FirearmPickup.OnDistributed`: map-distributed firearms receive a random
    /// attachment code (one attachment per slot), not the all-first-options code.
    #[test]
    fn map_pickups_get_random_attachment_codes() {
        let mut firearms = Firearms::new(FirearmTemplates {
            templates: HashMap::new(),
        });
        firearms.templates.templates.insert(23, template());
        let mut saw_second_slot0 = false;
        for serial in 100..140u16 {
            firearms.on_added(
                serial,
                23,
                AddReason::MapPickup,
                0,
                &mut Bank(HashMap::new()),
            );
            let code = firearms.get(serial).unwrap().code;
            // Exactly one attachment per slot: slot 0 is bit 0 or 1, slot 1 is bit 2.
            assert!(
                code & 0b011 != 0 && code & 0b011 != 0b011,
                "slot 0 one-of-two: {code:#b}"
            );
            assert_ne!(code & 0b100, 0, "slot 1 always selected: {code:#b}");
            saw_second_slot0 |= code & 0b010 != 0;
        }
        assert!(saw_second_slot0, "random codes must vary within slot 0");
    }

    #[test]
    fn snapshots_keep_depleted_magazine_chamber_and_attachments() {
        let mut firearms = Firearms::new(FirearmTemplates {
            templates: HashMap::new(),
        });
        firearms.templates.templates.insert(23, template());
        firearms.on_added(
            55,
            23,
            AddReason::MapPickup,
            0b110,
            &mut Bank(HashMap::new()),
        );
        let f = firearms.instances.get_mut(&55).unwrap();
        if let ArchetypeState::Automatic(st) = &mut f.state {
            st.magazine = 8;
            st.chambered = 1;
            st.cocked = true;
        }
        let before = firearms.new_player_sync();
        let code = firearms.get(55).unwrap().code;
        firearms.on_holstered(55);
        let effects = firearms.resync(55);
        assert_eq!(firearms.get(55).unwrap().magazine_ammo(), 7);
        assert_eq!(firearms.get(55).unwrap().chambered(), 1);
        assert_eq!(firearms.get(55).unwrap().code, code);
        assert!(matches!(effects[0], Effect::AttachmentCode(c) if c == code));
        assert_eq!(
            firearms.new_player_sync(),
            before,
            "late join and owner transfer see identical state"
        );
    }

    /// `always_update_into` appending to scratch is byte-for-byte identical to the
    /// `Vec`-returning `always_update_instance`, including emitted order and post-call state.
    #[test]
    fn always_update_into_matches_always_update_instance() {
        fn build() -> Firearms {
            let mut firearms = Firearms::new(FirearmTemplates {
                templates: HashMap::new(),
            });
            firearms.templates.templates.insert(23, template());
            firearms.on_added(
                23,
                23,
                AddReason::AdminCommand,
                0,
                &mut Bank(HashMap::new()),
            );
            firearms
        }
        let ctx = OwnerContext::default();
        let mut a = build();
        let mut b = build();
        let returned = a.always_update_instance(23, &ctx, 0.016, 1.0);
        let mut scratch = vec![Effect::AmmoChanged]; // proves append, not replace
        b.always_update_into(23, &ctx, 0.016, 1.0, &mut scratch);
        assert_eq!(format!("{returned:?}"), format!("{:?}", &scratch[1..]));
        assert!(matches!(scratch[0], Effect::AmmoChanged));
        assert_eq!(a.new_player_sync(), b.new_player_sync());
    }

    /// `NightVisionScopeAttachment.IsEmittingLight`: enabled in the code and ADS
    /// amount past 0.6 — not a flashlight substitute (hip or low ADS stays dark).
    #[test]
    fn night_vision_scope_emits_light_only_past_the_ads_threshold() {
        let mut firearms = Firearms::new(FirearmTemplates {
            templates: HashMap::new(),
        });
        let mut tmpl = template();
        // Attachment index 2 (sync id 2) carries the night-vision scope.
        tmpl.attachment_table.night_vision_scope_sync_id = Some(2);
        firearms.templates.templates.insert(23, tmpl);
        firearms.on_added(
            55,
            23,
            AddReason::AdminCommand,
            0b100,
            &mut Bank(HashMap::new()),
        );
        assert!(!firearms.is_emitting_light(55), "hip fire: ADS amount 0");

        let mut itmpl = inaccuracy::Template::default();
        itmpl.ads_sync_id = Some(9);
        let amount = {
            let f = firearms.get_mut(55).unwrap();
            let mut r = NetworkReader::new(&[1u8]);
            assert!(f.inaccuracy.on_command(&itmpl, 9, &mut r).unwrap());
            let mut out = Vec::new();
            // Default transition time 0.2 s at multiplier 1: 0.1 s in is ADS 0.5.
            f.inaccuracy.equip_update(&itmpl, 1.0, true, 0.0, &mut out);
            f.inaccuracy.equip_update(&itmpl, 1.0, true, 0.1, &mut out);
            f.inaccuracy.ads_amount()
        };
        assert!((amount - 0.5).abs() < 1e-4, "ADS amount {amount}");
        assert!(!firearms.is_emitting_light(55), "below the 0.6 threshold");

        {
            let f = firearms.get_mut(55).unwrap();
            let mut out = Vec::new();
            f.inaccuracy.equip_update(&itmpl, 1.0, true, 0.14, &mut out);
        }
        assert!(
            firearms.is_emitting_light(55),
            "past the threshold the scope emits light"
        );
    }

    /// The threshold is strict (`AdsAmount > 0.6f`) and the scope must also be
    /// enabled in the attachment code: at exactly 0.6, or with the code bit
    /// cleared at full ADS, the scope stays dark.
    #[test]
    fn night_vision_scope_boundary_and_disabled_code_stay_dark() {
        let mut firearms = Firearms::new(FirearmTemplates {
            templates: HashMap::new(),
        });
        let mut tmpl = template();
        tmpl.attachment_table.night_vision_scope_sync_id = Some(2);
        firearms.templates.templates.insert(23, tmpl);
        firearms.on_added(
            56,
            23,
            AddReason::AdminCommand,
            0b100,
            &mut Bank(HashMap::new()),
        );

        let mut itmpl = inaccuracy::Template::default();
        itmpl.ads_sync_id = Some(9);
        // Transition 0.5 s: at 0.30 s the amount is exactly 0.6 (binary-exact
        // scaling in the f64 offset computation).
        itmpl.transition_time = 0.5;
        {
            let f = firearms.get_mut(56).unwrap();
            let mut r = NetworkReader::new(&[1u8]);
            assert!(f.inaccuracy.on_command(&itmpl, 9, &mut r).unwrap());
            let mut out = Vec::new();
            f.inaccuracy.equip_update(&itmpl, 1.0, true, 0.0, &mut out);
            f.inaccuracy.equip_update(&itmpl, 1.0, true, 0.3, &mut out);
            assert_eq!(f.inaccuracy.ads_amount(), 0.6);
        }
        assert!(
            !firearms.is_emitting_light(56),
            "exactly 0.6 does not pass the strict threshold"
        );
        {
            let f = firearms.get_mut(56).unwrap();
            let mut out = Vec::new();
            f.inaccuracy.equip_update(&itmpl, 1.0, true, 0.31, &mut out);
            assert!(f.inaccuracy.ads_amount() > 0.6);
        }
        assert!(
            firearms.is_emitting_light(56),
            "past 0.6 with the bit set emits"
        );

        firearms.get_mut(56).unwrap().code = 0;
        assert!(
            !firearms.is_emitting_light(56),
            "scope disabled in the attachment code stays dark at full ADS"
        );
    }

    /// A no-op `AlwaysUpdate` serial is filtered out of the per-tick work list and produces no
    /// effects or state change when called directly; ordering of working serials stays sorted.
    #[test]
    fn always_update_serials_skip_no_op_archetypes() {
        let mut firearms = Firearms::new(FirearmTemplates {
            templates: HashMap::new(),
        });
        firearms.templates.templates.insert(23, template());
        // Automatic without `SubsequentShotsInaccuracyModule`: `AlwaysUpdate` is a no-op.
        firearms.on_added(5, 23, AddReason::MapPickup, 0, &mut Bank(HashMap::new()));
        firearms.on_added(9, 23, AddReason::MapPickup, 0, &mut Bank(HashMap::new()));
        assert!(!firearms.always_update_needed(5));
        assert!(!firearms.always_update_needed(9));
        assert!(!firearms.always_update_needed(u16::MAX)); // unknown serial
        let mut work = vec![1, 2, 3];
        firearms.always_update_serials_into(&mut work);
        assert!(
            work.is_empty(),
            "no working serials, scratch reused/cleared"
        );
        // Calling it directly on a no-op serial emits nothing and mutates nothing.
        let before = firearms.new_player_sync();
        let mut out = Vec::new();
        firearms.always_update_into(5, &OwnerContext::default(), 0.016, 1.0, &mut out);
        assert!(out.is_empty());
        assert_eq!(firearms.new_player_sync(), before);
    }

    /// `update_with_context_into` appending to scratch is identical to `update_with_context`.
    #[test]
    fn update_with_context_into_matches_update_with_context() {
        fn build() -> Firearms {
            let mut firearms = Firearms::new(FirearmTemplates {
                templates: HashMap::new(),
            });
            firearms.templates.templates.insert(23, template());
            firearms.on_added(7, 23, AddReason::AdminCommand, 0, &mut Bank(HashMap::new()));
            firearms.on_equipped(7, 0.0);
            firearms
        }
        let ctx = OwnerContext::default();
        let mut a = build();
        let mut b = build();
        let mut bank_a = Bank(HashMap::new());
        let mut bank_b = Bank(HashMap::new());
        let returned = a.update_with_context(7, &mut bank_a, &ctx, 1.0);
        let mut scratch = Vec::new();
        b.update_with_context_into(7, &mut bank_b, &ctx, 1.0, &mut scratch);
        assert_eq!(format!("{returned:?}"), format!("{scratch:?}"));
        assert_eq!(a.new_player_sync(), b.new_player_sync());
    }

    /// `on_removed` clears serial state so `always_update` stops touching the serial entirely
    /// (no retained work / no stale retained state after destroy).
    #[test]
    fn on_removed_drops_serial_from_always_update() {
        let mut firearms = Firearms::new(FirearmTemplates {
            templates: HashMap::new(),
        });
        firearms.templates.templates.insert(23, template());
        firearms.on_added(5, 23, AddReason::MapPickup, 0, &mut Bank(HashMap::new()));
        firearms.on_removed(5);
        assert!(firearms.get(5).is_none());
        assert!(!firearms.always_update_needed(5));
        let mut work = Vec::new();
        firearms.always_update_serials_into(&mut work);
        assert!(work.is_empty());
        let before = firearms.new_player_sync();
        assert!(
            firearms
                .always_update_instance(5, &OwnerContext::default(), 0.016, 1.0)
                .is_empty()
        );
        assert_eq!(firearms.new_player_sync(), before);
    }
}
