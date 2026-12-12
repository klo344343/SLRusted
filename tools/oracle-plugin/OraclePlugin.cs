using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Text;
using Interactables.Interobjects.DoorUtils;
using LabApi.Events.Arguments.ServerEvents;
using LabApi.Events.Handlers;
using LabApi.Loader.Features.Plugins;
using MapGeneration;
using MEC;
using Mirror;
using RoundRestarting;
using UnityEngine;
using Logger = LabApi.Features.Console.Logger;

namespace SLOracle;

/// <summary>
/// Dumps the generated facility (seed, rooms, doors, spawned network identities) to JSON after every
/// map generation, so the Rust map generator can be diffed against the original.
///
/// Environment variables:
///   SLORACLE_OUT      output directory (default: %AppData%/SCP Secret Laboratory/SLOracle)
///   SLORACLE_COLLECT  if set to N > 0, restarts the round after each dump until N layouts are collected
///   SLORACLE_QUIT     if set to 1, shuts the server (and LocalAdmin) down once dumping is finished
///   SLORACLE_PHYSICS  if set to 1, records the fixed-step Rigidbody probe instead of map dumps
///   SLORACLE_PICKUPS  if set to 1, records controlled drops of native pickup Rigidbody prototypes
///   SLORACLE_PICKUPS=gameplay samples native inventory drops and activated throws from a local dummy
///   SLORACLE_CONTROLLER if set to 1, records Unity CharacterController trajectories
///   SLORACLE_FPC      if set to 1, records the original server FpcMotor on a local dummy
///   SLORACLE_FPC=noclip records expiry and vertical motion after an authorized dummy toggle
///   SLORACLE_ELEVATORS if set to 1, records elevator chamber and panel assignments
///   SLORACLE_ELEVATORS=transitions records native door locks and chamber travel across groups
///   SLORACLE_DECONTAMINATION if set to 1, records the original countdown and SyncVars
///   SLORACLE_DECONTAMINATION_START=enabled starts its probe with a normal enabled countdown
///   SLORACLE_DECONTAMINATION_BOUNDARIES=1 tests crossing disabled phase deadlines (requires START=enabled)
///   SLORACLE_HITBOXES if set to 1, samples the native character Animator instead of map dumps
///   SLORACLE_EXPERIMENTAL_LOCKER if set to 1, records the generated experimental locker animation
///   SLORACLE_EXTENDED if set to 1, also writes extended.json (spawnpoints, rooms, doors, raycasts, role stats)
///
/// The item templates (InventoryItemLoader.AvailableItems) are dumped to items.json on the first
/// map generation, and the initial serialization of every spawned object (plus a fresh instance of
/// the player prefab) to spawns.json.
/// </summary>
public sealed class OraclePlugin : Plugin
{
    public override string Name => "SLOracle";
    public override string Description => "Dumps reference state for SLRusted differential tests.";
    public override string Author => "SLRusted";
    public override Version Version => new(0, 1, 0);
    public override Version RequiredApiVersion => new(LabApi.Features.LabApiProperties.CurrentVersion.Major, 0, 0);

    // Distributors and spawned objects settle after generation; give them a moment.
    private const float DumpDelaySeconds = 3f;
    private const float QuitDelaySeconds = 2f;

    private string _outDir = "";
    private int _collectTarget;
    private bool _quitWhenDone;
    private bool _physicsProbe;
    private bool _pickupProbe;
    private bool _gameplayPickupProbe;
    private bool _hitboxProbe;
    private bool _extendedProbe;
    private bool _controllerProbe;
    private bool _fpcProbe;
    private bool _fpcContactsProbe;
    private bool _scp127Probe;
    private bool _doorAnimationProbe;
    private bool _experimentalLockerProbe;
    private bool _noclipProbe;
    private bool _elevatorProbe;
    private bool _elevatorTransitionsProbe;
    private bool _decontaminationProbe;
    private bool _itemsDumped;
    // Pickups as created by the ItemDistributor (ItemSpawned fires before physics moves them).
    private readonly List<string> _distributed = new();

    public override void Enable()
    {
        _outDir = Environment.GetEnvironmentVariable("SLORACLE_OUT")
                  ?? Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.ApplicationData), "SCP Secret Laboratory", "SLOracle");
        int.TryParse(Environment.GetEnvironmentVariable("SLORACLE_COLLECT"), out _collectTarget);
        _quitWhenDone = Environment.GetEnvironmentVariable("SLORACLE_QUIT") == "1";
        _physicsProbe = Environment.GetEnvironmentVariable("SLORACLE_PHYSICS") == "1";
        _pickupProbe = Environment.GetEnvironmentVariable("SLORACLE_PICKUPS") == "1";
        _gameplayPickupProbe = Environment.GetEnvironmentVariable("SLORACLE_PICKUPS") == "gameplay";
        _hitboxProbe = Environment.GetEnvironmentVariable("SLORACLE_HITBOXES") == "1";
        _extendedProbe = Environment.GetEnvironmentVariable("SLORACLE_EXTENDED") == "1";
        _controllerProbe = Environment.GetEnvironmentVariable("SLORACLE_CONTROLLER") == "1";
        _fpcProbe = Environment.GetEnvironmentVariable("SLORACLE_FPC") == "1";
        _fpcContactsProbe = Environment.GetEnvironmentVariable("SLORACLE_FPC") == "contacts";
        _scp127Probe = Environment.GetEnvironmentVariable("SLORACLE_SCP127") == "1";
        _doorAnimationProbe = Environment.GetEnvironmentVariable("SLORACLE_DOOR_ANIMATION") == "1";
        _experimentalLockerProbe = Environment.GetEnvironmentVariable("SLORACLE_EXPERIMENTAL_LOCKER") == "1";
        _noclipProbe = Environment.GetEnvironmentVariable("SLORACLE_FPC") == "noclip";
        _elevatorProbe = Environment.GetEnvironmentVariable("SLORACLE_ELEVATORS") == "1";
        _elevatorTransitionsProbe = Environment.GetEnvironmentVariable("SLORACLE_ELEVATORS") == "transitions";
        _decontaminationProbe = Environment.GetEnvironmentVariable("SLORACLE_DECONTAMINATION") == "1";
        Directory.CreateDirectory(_outDir);
        ServerEvents.MapGenerated += OnMapGenerated;
        ServerEvents.ItemSpawned += OnItemSpawned;
        Logger.Info($"SLOracle enabled, writing to {_outDir}" + (_collectTarget > 0 ? $", collecting {_collectTarget} layouts" : ""));
    }

    public override void Disable()
    {
        ServerEvents.MapGenerated -= OnMapGenerated;
        ServerEvents.ItemSpawned -= OnItemSpawned;
    }

    private void OnItemSpawned(ItemSpawnedEventArgs ev)
    {
        var pickup = ev.Pickup.Base;
        var json = new JsonWriter();
        json.BeginObject();
        json.Key("item_type").Number((int)pickup.Info.ItemId);
        json.Key("weight").Float(pickup.Info.WeightKg);
        json.Key("spawned").Bool(pickup.netId != 0);
        json.Transform(pickup.transform);
        json.EndObject();
        _distributed.Add(json.ToString());
    }

    private void OnMapGenerated(MapGeneratedEventArgs ev)
    {
#if SLORACLE_15
        if (Environment.GetEnvironmentVariable("SLORACLE_SCP953_TERMINAL") == "1")
        {
            Timing.CallDelayed(DumpDelaySeconds, () => Timing.RunCoroutine(
                Scp953FrozenProbe.Record(_outDir, ev.Seed, _quitWhenDone ? (Action)ScheduleShutdown : null),
                Segment.Update));
            return;
        }
#endif
        if (_experimentalLockerProbe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () => Timing.RunCoroutine(
                ExperimentalLockerProbe.Record(_outDir, ev.Seed, _quitWhenDone ? (Action)ScheduleShutdown : null),
                Segment.LateUpdate));
            return;
        }
        if (_scp127Probe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () => Timing.RunCoroutine(
                Scp127Probe.Record(_outDir, ev.Seed, _quitWhenDone ? (Action)ScheduleShutdown : null),
                Segment.Update));
            return;
        }
        if (_doorAnimationProbe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () => Timing.RunCoroutine(
                DoorAnimationProbe.Record(_outDir, ev.Seed, _quitWhenDone ? (Action)ScheduleShutdown : null),
                Segment.LateUpdate));
            return;
        }
        if (_fpcContactsProbe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () => Timing.RunCoroutine(
                FpcContactProbe.Record(_outDir, ev.Seed, _quitWhenDone ? (Action)ScheduleShutdown : null),
                Segment.Update));
            return;
        }
        if (_fpcProbe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () => Timing.RunCoroutine(
                FpcProbe.Record(_outDir, ev.Seed, _quitWhenDone ? (Action)ScheduleShutdown : null),
                Segment.Update));
            return;
        }
        if (_noclipProbe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () => Timing.RunCoroutine(
                FpcProbe.RecordNoclip(_outDir, ev.Seed, _quitWhenDone ? (Action)ScheduleShutdown : null),
                Segment.Update));
            return;
        }
        if (_pickupProbe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () => Timing.RunCoroutine(
                PickupProbe.Record(_outDir, _quitWhenDone ? (Action)ScheduleShutdown : null),
                Segment.FixedUpdate));
            return;
        }
        if (_gameplayPickupProbe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () => Timing.RunCoroutine(
                PickupProbe.RecordGameplay(_outDir, ev.Seed, _quitWhenDone ? (Action)ScheduleShutdown : null),
                Segment.FixedUpdate));
            return;
        }
#if !SLORACLE_15
        // 15.0 reworked ElevatorChamber (abstract) and DecontaminationController
        // (elapsed-time API); those probes do not compile against 15.0 yet.
        if (_decontaminationProbe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () => Timing.RunCoroutine(
                DecontaminationProbe.Record(_outDir, ev.Seed, _quitWhenDone ? (Action)ScheduleShutdown : null),
                Segment.Update));
            return;
        }
        if (_elevatorProbe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () =>
            {
                try { ElevatorProbe.Record(_outDir, ev.Seed); }
                catch (Exception e) { Logger.Error($"SLOracle: elevator probe failed: {e}"); }
                finally { if (_quitWhenDone) ScheduleShutdown(); }
            });
            return;
        }
        if (_elevatorTransitionsProbe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () => Timing.RunCoroutine(
                ElevatorProbe.RecordTransitions(_outDir, ev.Seed, _quitWhenDone ? (Action)ScheduleShutdown : null),
                Segment.Update));
            return;
        }
#endif
        if (_controllerProbe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () =>
                Timing.RunCoroutine(CharacterControllerProbe.Record(_outDir, _quitWhenDone), Segment.Update));
            return;
        }
        if (_hitboxProbe)
        {
            Timing.CallDelayed(DumpDelaySeconds, () =>
            {
                try
                {
                    HitboxProbe.Record(_outDir);
                }
                catch (Exception e)
                {
                    Logger.Error($"SLOracle: hitbox probe failed: {e}");
                }
                finally
                {
                    if (_quitWhenDone)
                        ScheduleShutdown();
                }
            });
            return;
        }
        if (_physicsProbe)
        {
            Timing.RunCoroutine(PhysicsProbe.Record(_outDir, _quitWhenDone), Segment.FixedUpdate);
            return;
        }
        int seed = ev.Seed;
        _distributed.Clear();
        Timing.CallDelayed(DumpDelaySeconds, () =>
        {
            try
            {
                string path = Path.Combine(_outDir, $"map_{seed}.json");
                File.WriteAllText(path, DumpMap(seed));
                Logger.Info($"SLOracle: dumped seed {seed} -> {path}");
                if (_extendedProbe)
                {
                    ExtendedProbe.Record(_outDir, seed);
                }
                if (!_itemsDumped)
                {
                    string itemsPath = Path.Combine(_outDir, "items.json");
                    File.WriteAllText(itemsPath, DumpItems());
                    _itemsDumped = true;
                    Logger.Info($"SLOracle: dumped item templates -> {itemsPath}");
                    string spawnsPath = Path.Combine(_outDir, "spawns.json");
                    File.WriteAllText(spawnsPath, DumpSpawns());
                    Logger.Info($"SLOracle: dumped spawn payloads -> {spawnsPath}");
                }
            }
            catch (Exception e)
            {
                Logger.Error($"SLOracle: dump failed for seed {seed}: {e}");
                return;
            }

            if (_collectTarget > 0 && Directory.GetFiles(_outDir, "map_*.json").Length < _collectTarget)
            {
#if SLORACLE_15
                RoundRestart.ServerRestartRound();
#else
                RoundRestart.InitiateRoundRestart();
#endif
            }
            else if (_quitWhenDone)
            {
                Logger.Info("SLOracle: done, shutting down");
                ScheduleShutdown();
            }
        });
    }

    private static void ScheduleShutdown()
    {
        // Let LocalAdmin receive the shutdown entry before exiting Unity.
        ServerConsole.AddOutputEntry(default(ServerOutput.ExitActionShutdownEntry));
        Timing.CallDelayed(QuitDelaySeconds, () => Shutdown.Quit());
    }

    private string DumpMap(int seed)
    {
        var json = new JsonWriter();
        json.BeginObject();
        json.Key("game_version").String(GameCore.Version.VersionString);
        json.Key("seed").Number(seed);

        json.Key("rooms").BeginArray();
        foreach (var room in RoomIdentifier.AllRoomIdentifiers.OrderBy(r => r.transform.position.x).ThenBy(r => r.transform.position.z))
        {
            json.BeginObject();
            json.Key("object").String(room.gameObject.name);
            json.Key("name").String(room.Name.ToString());
            json.Key("shape").String(room.Shape.ToString());
            json.Key("zone").String(room.Zone.ToString());
            json.Transform(room.transform);
            json.EndObject();
        }
        json.EndArray();

        json.Key("doors").BeginArray();
        foreach (var door in DoorVariant.AllDoors.OrderBy(d => d.netId))
        {
            json.BeginObject();
            json.Key("net_id").Number(door.netId);
            json.Key("type").String(door.GetType().FullName);
            json.Key("name").String(door.DoorName);
            json.Key("object").String(door.gameObject.name);
            json.Transform(door.transform);
            json.EndObject();
        }
        json.EndArray();

        json.Key("identities").BeginArray();
        foreach (var identity in NetworkServer.spawned.Values.Where(i => i != null).OrderBy(i => i.netId))
        {
            json.BeginObject();
            json.Key("net_id").Number(identity.netId);
            json.Key("scene_id").String(identity.sceneId.ToString("X16"));
            json.Key("asset_id").Number(identity.assetId);
            json.Key("object").String(identity.gameObject.name);
            json.Key("behaviours").BeginArray();
            foreach (var b in identity.NetworkBehaviours) json.String(b.GetType().FullName);
            json.EndArray();
            json.Transform(identity.transform);
            var scale = identity.transform.lossyScale;
            json.Key("scale").BeginArray().Float(scale.x).Float(scale.y).Float(scale.z).EndArray();
            json.EndObject();
        }
        json.EndArray();

        json.Key("distributed_pickups").Raw("[" + string.Join(",", _distributed) + "]");

        json.Key("pickups").BeginArray();
        foreach (var pickup in UnityEngine.Object.FindObjectsByType<InventorySystem.Items.Pickups.ItemPickupBase>(FindObjectsInactive.Include, FindObjectsSortMode.None)
                     .OrderBy(p => p.Info.Serial))
        {
            json.BeginObject();
            json.Key("item_type").Number((int)pickup.Info.ItemId);
            json.Key("serial").Number(pickup.Info.Serial);
            json.Key("weight").Float(pickup.Info.WeightKg);
            json.Key("locked").Bool(pickup.Info.Locked);
            json.Key("net_id").Number(pickup.netId);
            var locker = pickup.GetComponentInParent<MapGeneration.Distributors.Locker>(true);
            if (locker != null)
            {
                var chamber = pickup.GetComponentInParent<MapGeneration.Distributors.LockerChamber>(true);
                json.Key("locker").BeginObject();
                json.Key("object").String(locker.gameObject.name);
                json.Key("net_id").Number(locker.netId);
                json.Key("chamber").Number(chamber == null ? -1 : Array.IndexOf(locker.Chambers, chamber));
                json.Transform(locker.transform);
                json.EndObject();
            }
            json.Transform(pickup.transform);
            json.EndObject();
        }
        json.EndArray();

        json.EndObject();
        return json.ToString();
    }

    private static readonly System.Reflection.MethodInfo SerializeBehaviour =
        typeof(NetworkBehaviour).GetMethod("Serialize", System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Instance)!;

    private static void Identity(JsonWriter json, NetworkIdentity identity)
    {
        json.BeginObject();
        json.Key("net_id").Number(identity.netId);
        json.Key("scene_id").String(identity.sceneId.ToString("X16"));
        json.Key("asset_id").Number(identity.assetId);
        json.Key("object").String(identity.gameObject.name);
        // What SendSpawnMessage puts in the spawn message.
        var t = identity.transform;
        json.Key("local_position").BeginArray().Float(t.localPosition.x).Float(t.localPosition.y).Float(t.localPosition.z).EndArray();
        json.Key("local_rotation").BeginArray().Float(t.localRotation.x).Float(t.localRotation.y).Float(t.localRotation.z).Float(t.localRotation.w).EndArray();
        json.Key("local_scale").BeginArray().Float(t.localScale.x).Float(t.localScale.y).Float(t.localScale.z).EndArray();
        json.Key("behaviours").BeginArray();
        foreach (var behaviour in identity.NetworkBehaviours)
        {
            var writer = new NetworkWriter();
            SerializeBehaviour.Invoke(behaviour, new object[] { writer, true });
            json.BeginObject();
            json.Key("script").String(behaviour.GetType().FullName);
            json.Key("initial").String(BitConverter.ToString(writer.ToArray()).Replace("-", ""));
            json.EndObject();
        }
        json.EndArray();
        json.EndObject();
    }

    private static string DumpSpawns()
    {
        var json = new JsonWriter();
        json.BeginObject();
        json.Key("game_version").String(GameCore.Version.VersionString);
        json.Key("spawned").BeginArray();
        foreach (var identity in NetworkServer.spawned.Values.OrderBy(i => i.netId))
            Identity(json, identity);
        json.EndArray();
        // A player object as Instantiate creates it (Awake has run, nothing else), never spawned.
        var player = UnityEngine.Object.Instantiate(NetworkManager.singleton.playerPrefab);
        try
        {
            json.Key("player_prefab");
            Identity(json, player.GetComponent<NetworkIdentity>());
        }
        finally
        {
            UnityEngine.Object.Destroy(player);
        }
        json.EndObject();
        return json.ToString();
    }

    private static string DumpItems()
    {
        var json = new JsonWriter();
        json.BeginObject();
        json.Key("game_version").String(GameCore.Version.VersionString);
        json.Key("items").BeginArray();
        foreach (var item in InventorySystem.InventoryItemLoader.AvailableItems.Values.OrderBy(i => (int)i.ItemTypeId))
        {
            json.BeginObject();
            json.Key("item_type").Number((int)item.ItemTypeId);
            json.Key("name").String(item.ItemTypeId.ToString());
            json.Key("script").String(item.GetType().FullName);
            json.Key("prefab").String(item.gameObject.name);
            json.Key("category").Number((int)item.Category);
#if SLORACLE_15
            json.Key("tier_flags").Number((long)(uint)item.Flags);
#else
            json.Key("tier_flags").Number((int)item.TierFlags);
#endif
            json.Key("weight").Float(item.Weight);
            var pickup = item.PickupDropModel;
            if (pickup == null)
            {
                json.Key("pickup").String(null);
            }
            else
            {
                json.Key("pickup").BeginObject();
                json.Key("script").String(pickup.GetType().FullName);
                json.Key("prefab").String(pickup.gameObject.name);
                json.Key("asset_id").Number(pickup.netIdentity.assetId);
                if (pickup is InventorySystem.Items.Firearms.Ammo.AmmoPickup ammo)
                    json.Key("saved_ammo").Number(ammo.SavedAmmo);
                json.EndObject();
            }
            json.EndObject();
        }
        json.EndArray();
        json.EndObject();
        return json.ToString();
    }

    /// <summary>Minimal JSON writer, to avoid depending on the game's serializers.</summary>
    internal sealed class JsonWriter
    {
        private readonly StringBuilder _sb = new();
        // One entry per open container: whether the next element needs a leading comma.
        private readonly Stack<bool> _needsComma = new();
        private bool _afterKey;

        public JsonWriter BeginObject() { BeforeValue(); _sb.Append('{'); _needsComma.Push(false); return this; }
        public JsonWriter EndObject() { _sb.Append('}'); _needsComma.Pop(); return this; }
        public JsonWriter BeginArray() { BeforeValue(); _sb.Append('['); _needsComma.Push(false); return this; }
        public JsonWriter EndArray() { _sb.Append(']'); _needsComma.Pop(); return this; }

        public JsonWriter Key(string key)
        {
            BeforeValue();
            AppendEscaped(key);
            _sb.Append(':');
            _afterKey = true;
            return this;
        }

        public JsonWriter String(string? value)
        {
            BeforeValue();
            if (value == null) _sb.Append("null");
            else AppendEscaped(value);
            return this;
        }

        public JsonWriter Bool(bool value) { BeforeValue(); _sb.Append(value ? "true" : "false"); return this; }
        public JsonWriter Raw(string json) { BeforeValue(); _sb.Append(json); return this; }
        public JsonWriter Number(long value) { BeforeValue(); _sb.Append(value.ToString(CultureInfo.InvariantCulture)); return this; }
        public JsonWriter Number(ulong value) { BeforeValue(); _sb.Append(value.ToString(CultureInfo.InvariantCulture)); return this; }

        public void Transform(Transform t)
        {
            Vector3 p = t.position;
            Quaternion r = t.rotation;
            Key("position").BeginArray().Float(p.x).Float(p.y).Float(p.z).EndArray();
            Key("rotation").BeginArray().Float(r.x).Float(r.y).Float(r.z).Float(r.w).EndArray();
        }

        public JsonWriter Float(float f) { BeforeValue(); _sb.Append(f.ToString("R", CultureInfo.InvariantCulture)); return this; }

        private void BeforeValue()
        {
            if (_afterKey) { _afterKey = false; return; }
            if (_needsComma.Count == 0) return;
            if (_needsComma.Pop()) _sb.Append(',');
            _needsComma.Push(true);
        }

        private void AppendEscaped(string s)
        {
            _sb.Append('"');
            foreach (char c in s)
            {
                switch (c)
                {
                    case '"': _sb.Append("\\\""); break;
                    case '\\': _sb.Append("\\\\"); break;
                    case '\n': _sb.Append("\\n"); break;
                    case '\r': _sb.Append("\\r"); break;
                    case '\t': _sb.Append("\\t"); break;
                    default:
                        if (c < 0x20) _sb.Append("\\u").Append(((int)c).ToString("x4"));
                        else _sb.Append(c);
                        break;
                }
            }
            _sb.Append('"');
        }

        public override string ToString() => _sb.ToString();
    }
}
