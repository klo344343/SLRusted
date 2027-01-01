//! The player object (`ReferenceHub` prefab): what the server sets on it when it is instantiated
//! (`Awake`, field initializers), on the frame after (`Start`, the first `Update`) and over time.
//!
//! Only the parts that change replicated state are ported here; each step names the game code it
//! follows.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use mirror_proto::component::ListChange;
use serde_json::{Value, json};

use crate::objects::{ObjectError, instantiate, set_sync_var};
use sl_net::world::NetObject;
use sl_proto::{CokeStack, ObjectTemplate, Schema, Templates};

/// `RecyclablePlayerId`'s id pool: freed ids are reused once 16 of them are queued.
#[derive(Debug, Default)]
pub struct PlayerIds {
    free: VecDeque<i32>,
    auto_increment: i32,
}

impl PlayerIds {
    const MIN_QUEUE: usize = 16;

    /// `new RecyclablePlayerId(useMinQueue: true)`.
    pub fn allocate(&mut self) -> i32 {
        if self.free.len() >= Self::MIN_QUEUE {
            self.free.pop_front().unwrap()
        } else {
            self.auto_increment += 1;
            self.auto_increment
        }
    }

    /// `RecyclablePlayerId.Destroy`.
    pub fn release(&mut self, id: i32) {
        if id != 0 {
            self.free.push_back(id);
        }
    }
}

/// Server configuration the player components read.
#[derive(Clone, Debug)]
pub struct PlayerConfig {
    /// `serverinfo_pastebin_id`.
    pub pastebin: String,
    /// `CustomNetworkManager.slots` (`max_players`).
    pub slots: u16,
    /// `player_info_range`.
    pub player_info_range: f32,
}

impl Default for PlayerConfig {
    fn default() -> Self {
        Self {
            pastebin: "7wV681fT".into(),
            slots: 20,
            player_info_range: 10.0,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PlayerError {
    #[error("the player prefab is missing from the templates")]
    NoPrefab,
    #[error("the player prefab has no {0}")]
    MissingComponent(String),
    #[error("no virtual dummy connection id is available")]
    DummyConnectionExhausted,
    #[error("could not attach a dummy player identity")]
    DummyIdentityUnavailable,
    #[error(transparent)]
    Object(#[from] ObjectError),
}

const HUB: &str = "ReferenceHub";
const EFFECTS: &str = "PlayerEffectsController";
const INVENTORY: &str = "InventorySystem.Inventory";
const CLASS_MANAGER: &str = "CharacterClassManager";
const NICKNAME: &str = "NicknameSync";
const AUTH: &str = "CentralAuth.PlayerAuthenticationManager";
const ENCRYPTION: &str = "EncryptedChannelManager";
const SERVER_TIME: &str = "ServerTime";
const QUERY_PROCESSOR: &str = "RemoteAdmin.QueryProcessor";

/// Builds player objects from the prefab template.
pub struct PlayerFactory {
    schema: Arc<Schema>,
    template: ObjectTemplate,
    /// Ordered effects kept by `PlayerEffectsController.Awake`.
    effects: Vec<String>,
    /// `TickingEffectBase.TimeBetweenTicks` by effect script.
    tick_intervals: HashMap<String, f32>,
    tick_damage: HashMap<String, f32>,
    pub(crate) disabled_speed_multiplier: f32,
    pub(crate) hypothermia: Option<crate::scp244::Hypothermia>,
    /// `CokeBase.StackMultipliers` by effect script.
    cola_stacks: HashMap<String, Vec<CokeStack>>,
    /// `GameCore.Version.ActiveHoliday`, used by `IHolidayEffect.IsAvailable`.
    pub(crate) active_holiday: i32,
    pub config: PlayerConfig,
}

impl PlayerFactory {
    /// `active_holiday` is `GameCore.Version.ActiveHoliday` (0 = none).
    pub fn new(
        schema: Arc<Schema>,
        templates: &Templates,
        config: PlayerConfig,
        active_holiday: i32,
    ) -> Result<Self, PlayerError> {
        let template = templates
            .prefabs
            .values()
            .find(|p| p.object == "Player")
            .ok_or(PlayerError::NoPrefab)?
            .clone();
        let index = template
            .behaviour_index(EFFECTS)
            .ok_or_else(|| PlayerError::MissingComponent(EFFECTS.into()))?;
        // Awake: every StatusEffectBase in the (active) effects hierarchy, except holiday effects
        // not available now (IHolidayEffect.IsAvailable on a release build).
        let effects = template.behaviours[index]
            .effects
            .iter()
            .filter(|e| e.active)
            .filter(|e| match schema.status_effects.get(&e.script) {
                None => false,
                Some(None) => true,
                Some(Some(h)) => h
                    .holidays
                    .as_ref()
                    .is_none_or(|h| h.is_empty() || h.contains(&active_holiday)),
            })
            .map(|e| e.script.clone())
            .collect();
        let tick_intervals = template.behaviours[index]
            .effects
            .iter()
            .filter_map(|e| Some((e.script.clone(), e.time_between_ticks?)))
            .collect();
        let tick_damage = template.behaviours[index]
            .effects
            .iter()
            .filter_map(|e| Some((e.script.clone(), e.tick_damage?)))
            .collect();
        let disabled_speed_multiplier = template.behaviours[index]
            .effects
            .iter()
            .find(|e| e.active && e.script == crate::effects::Effect::Disabled.script())
            .and_then(|e| e.parameters["SpeedMultiplier"].as_f64())
            // Older extractions leave the server-side modifier neutral.
            .map_or(1.0, |v| v as f32);
        let hypothermia = crate::scp244::Hypothermia::load(&template.behaviours[index].effects);
        let cola_stacks = template.behaviours[index]
            .effects
            .iter()
            .filter_map(|e| Some((e.script.clone(), e.cola_stacks.clone()?)))
            .collect();
        let factory = Self {
            schema,
            template,
            effects,
            tick_intervals,
            tick_damage,
            disabled_speed_multiplier,
            hypothermia,
            cola_stacks,
            active_holiday,
            config,
        };
        for script in [
            HUB,
            INVENTORY,
            CLASS_MANAGER,
            NICKNAME,
            AUTH,
            ENCRYPTION,
            SERVER_TIME,
        ] {
            factory.component(script)?;
        }
        Ok(factory)
    }

    /// Minimal factory for session tests whose roster exists only to resolve connection ids.
    #[cfg(test)]
    pub(crate) fn test_stub() -> Self {
        let schema: Arc<Schema> = Arc::new(
            serde_json::from_value(serde_json::json!({
                "messages": [], "behaviours": [], "writers": {}, "generated_writers": {}
            }))
            .expect("minimal player schema"),
        );
        Self {
            schema,
            template: ObjectTemplate {
                scene_id: 0,
                asset_id: 0,
                server_only: false,
                object: "Player".into(),
                local_scale: [1.0; 3],
                local_position: [0.0; 3],
                local_rotation: [0.0, 0.0, 0.0, 1.0],
                net_id_waypoint: false,
                colliders: Vec::new(),
                behaviours: Vec::new(),
            },
            effects: Vec::new(),
            tick_intervals: HashMap::new(),
            tick_damage: HashMap::new(),
            disabled_speed_multiplier: 1.0,
            hypothermia: None,
            cola_stacks: HashMap::new(),
            active_holiday: 0,
            config: PlayerConfig::default(),
        }
    }

    /// Effect-store unit harness only: no prefab, object, wire order or PB2 fixture.
    #[cfg(test)]
    pub(crate) fn test_stub_for_white_candy_clock() -> Self {
        use crate::effects::Effect;
        let mut factory = Self::test_stub();
        factory.active_holiday = crate::seasonal::holiday::HALLOWEEN;
        factory.effects = [
            Effect::WhiteCandy,
            Effect::TemporaryBypass,
            Effect::MovementBoost,
        ]
        .into_iter()
        .map(|effect| effect.script().to_owned())
        .collect();
        factory
    }

    #[cfg(test)]
    pub(crate) fn test_stub_with_invisible_effect() -> Self {
        let mut factory = Self::test_stub();
        factory
            .effects
            .push(crate::effects::Effect::Invisible.script().into());
        factory
    }

    #[cfg(test)]
    pub(crate) fn test_stub_with_scp1576_effect() -> Self {
        let mut factory = Self::test_stub();
        factory
            .effects
            .push(crate::effects::Effect::Scp1576.script().into());
        factory
    }

    #[cfg(test)]
    pub(crate) fn test_stub_with_scp1344_effect() -> Self {
        let mut factory = Self::test_stub();
        factory.effects = [
            crate::effects::Effect::Scp1344,
            crate::effects::Effect::Blindness,
            crate::effects::Effect::Scp1344Detected,
        ]
        .into_iter()
        .map(|effect| effect.script().to_owned())
        .collect();
        factory
    }

    #[cfg(test)]
    pub(crate) fn test_stub_with_strangled_effect() -> Self {
        let mut factory = Self::test_stub();
        factory
            .effects
            .push(crate::effects::Effect::Strangled.script().into());
        factory
    }

    #[cfg(test)]
    pub(crate) fn test_stub_with_grappled_effect() -> Self {
        let mut factory = Self::test_stub();
        factory
            .effects
            .push(crate::effects::Effect::Grappled.script().into());
        factory
    }

    #[cfg(test)]
    pub(crate) fn test_stub_with_grapple_and_hexed_effects() -> Self {
        let mut factory = Self::test_stub_with_grappled_effect();
        factory
            .effects
            .push(crate::effects::Effect::Hexed.script().into());
        factory
    }

    pub(crate) fn ambient_sound(&self) -> Option<crate::players::ambient::AmbientSound> {
        crate::players::ambient::AmbientSound::from_template(&self.template)
    }

    /// The component index (`NetworkBehaviour.ComponentIndex`) of a script on the player.
    pub fn component_index(&self, script: &str) -> Option<u8> {
        self.template.behaviour_index(script).map(|i| i as u8)
    }

    pub fn effect_count(&self) -> usize {
        self.effects.len()
    }

    /// `TickingEffectBase.TimeBetweenTicks` of a ticking effect.
    pub fn tick_interval(&self, script: &str) -> Option<f32> {
        self.tick_intervals.get(script).copied()
    }

    pub(crate) fn tick_damage(&self, script: &str) -> Option<f32> {
        self.tick_damage.get(script).copied()
    }

    /// `CokeBase.StackMultipliers` of a cola effect, indexed by intensity (clamped by the
    /// caller, as `CokeBase.IntensityChanged` does).
    pub fn cola_stacks(&self, script: &str) -> Option<&[CokeStack]> {
        self.cola_stacks.get(script).map(Vec::as_slice)
    }

    pub fn effect_index(&self, script: &str) -> Option<usize> {
        self.effects.iter().position(|name| name == script)
    }

    /// `IHolidayEffect.IsAvailable`: unavailable effects are absent from `AllEffects`, so no
    /// server path can enable them while the holiday is inactive.
    pub(crate) fn effect_available(&self, script: &str) -> bool {
        crate::effects::Effect::from_script(script).is_some_and(|effect| {
            effect.available(self.active_holiday) && self.effect_index(script).is_some()
        })
    }

    #[cfg(test)]
    pub(crate) fn fog_effect_component(&self) -> (usize, usize) {
        (
            self.effect_index(crate::effects::Effect::FogControl.script())
                .unwrap(),
            self.template.behaviour_index(EFFECTS).unwrap(),
        )
    }

    /// Writes the `PlayerEffectsController._syncEffectsIntensity` byte for an effect. The index is
    /// the position in this factory's filtered `AllEffects` list, which is exactly the
    /// holiday-specific index on the wire; an inactive holiday effect is never written.
    pub(crate) fn set_effect(
        &self,
        object: &mut NetObject,
        effect: crate::effects::Effect,
        intensity: u8,
    ) {
        let Some(index) = self.effect_index(effect.script()) else {
            return;
        };
        if !self.effect_available(effect.script()) {
            return;
        }
        let component = self
            .template
            .behaviour_index(EFFECTS)
            .expect("effects component");
        let list = &mut object.components[component].state_mut().lists[0];
        if list
            .items()
            .get(index)
            .is_some_and(|bytes| bytes != &[intensity])
        {
            list.apply(ListChange::Set(index as u32, vec![intensity]));
        }
    }

    fn component(&self, script: &str) -> Result<usize, PlayerError> {
        self.template
            .behaviour_index(script)
            .ok_or_else(|| PlayerError::MissingComponent(script.into()))
    }

    /// Sets a SyncVar by name, marking it dirty if the value changes.
    pub fn set(
        &self,
        object: &mut NetObject,
        script: &str,
        sync_var: &str,
        value: Value,
    ) -> Result<bool, PlayerError> {
        Ok(set_sync_var(
            &self.schema,
            &self.template,
            object,
            script,
            sync_var,
            value,
        )?)
    }

    /// The encoded value of a SyncVar.
    pub fn get<'o>(&self, object: &'o NetObject, script: &str, sync_var: &str) -> Option<&'o [u8]> {
        let c = self.template.behaviour_index(script)?;
        let i = self.template.behaviours[c].sync_var_index(sync_var)?;
        Some(object.components[c].state().sync_vars.get(i))
    }

    /// `Instantiate(playerPrefab)`: field initializers and `Awake`, i.e. the state the spawn
    /// message carries.
    pub fn instantiate(&self, player_id: i32) -> Result<NetObject, PlayerError> {
        let mut object = instantiate(&self.template);
        // ReferenceHub.Awake: Network_playerId = new RecyclablePlayerId(useMinQueue: true).
        self.set(&mut object, HUB, "_playerId", json!({ "Value": player_id }))?;
        // PlayerEffectsController.Awake: one intensity byte per effect.
        let effects = self.component(EFFECTS)?;
        object.components[effects].state_mut().lists[0].reset(vec![vec![0]; self.effects.len()]);
        // Inventory: CurItem = ItemIdentifier.None (field initializer).
        self.set(
            &mut object,
            INVENTORY,
            "CurItem",
            json!({ "TypeId": -1, "SerialNumber": 0 }),
        )?;
        Ok(object)
    }

    /// The first frame after spawning: `Start` of every component and the first `Update`.
    pub fn start(
        &self,
        object: &mut NetObject,
        is_host: bool,
        server_random: &str,
        override_password_enabled: bool,
    ) -> Result<(), PlayerError> {
        // QueryProcessor.Start: whether the Remote Admin panel offers password login.
        self.set(
            object,
            QUERY_PROCESSOR,
            "OverridePasswordEnabled",
            json!(override_password_enabled),
        )?;
        // NicknameSync.Start.
        self.set(
            object,
            NICKNAME,
            "ViewRange",
            json!(self.config.player_info_range),
        )?;
        // Inventory.Update → UpdateMovementModifiers with no modifiers active.
        self.set(object, INVENTORY, "_syncStaminaModifier", json!(1.0))?;
        self.set(object, INVENTORY, "_syncMovementMultiplier", json!(1.0))?;
        self.set(object, INVENTORY, "_syncMovementLimiter", json!(f32::MAX))?;
        self.set(object, INVENTORY, "_syncSprintMultiplier", json!(1.0))?;
        if is_host {
            // CharacterClassManager.Start / Update (local player only).
            self.set(
                object,
                CLASS_MANAGER,
                "Pastebin",
                json!(self.config.pastebin),
            )?;
            self.set(
                object,
                CLASS_MANAGER,
                "MaxPlayers",
                json!(self.config.slots),
            )?;
            // NicknameSync.Start on a dedicated server.
            self.set(object, NICKNAME, "_myNickSync", json!("Dedicated Server"))?;
            // PlayerAuthenticationManager.Start: UserId = "ID_Dedicated", synced as is.
            self.set(object, AUTH, "SyncedUserId", json!("ID_Dedicated"))?;
            // EncryptedChannelManager.Start: the server's random salt.
            self.set(object, ENCRYPTION, "ServerRandom", json!(server_random))?;
        }
        Ok(())
    }

    /// `ServerTime.IncreaseTime`, every second on the host player.
    pub fn set_server_time(&self, host: &mut NetObject, seconds: i32) -> Result<(), PlayerError> {
        self.set(host, SERVER_TIME, "timeFromStartup", json!(seconds))
            .map(|_| ())
    }

    /// `PlayerAuthenticationManager.Start` on a `DummyNetworkConnection`.
    pub fn start_dummy(&self, object: &mut NetObject) -> Result<(), PlayerError> {
        self.set(
            object,
            AUTH,
            "SyncedUserId",
            json!(crate::auth::DUMMY_USER_ID),
        )?;
        Ok(())
    }

    /// `NicknameSync.MyNick`, set by `DummyUtils.SpawnDummy` before network spawning.
    pub fn set_dummy_nickname(
        &self,
        object: &mut NetObject,
        nickname: &str,
    ) -> Result<(), PlayerError> {
        self.set(object, NICKNAME, "_myNickSync", json!(nickname))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_recycled_after_sixteen() {
        let mut ids = PlayerIds::default();
        let first: Vec<i32> = (0..20).map(|_| ids.allocate()).collect();
        assert_eq!(first, (1..=20).collect::<Vec<_>>());
        for id in 1..=15 {
            ids.release(id);
        }
        assert_eq!(ids.allocate(), 21, "15 queued ids are not reused yet");
        ids.release(16);
        assert_eq!(ids.allocate(), 1);
    }
}
