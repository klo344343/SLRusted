using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using InventorySystem;
using InventorySystem.Items;
using InventorySystem.Items.Autosync;
using InventorySystem.Items.Pickups;
using MapGeneration.Distributors;
using MEC;
using Mirror;
using NetworkManagerUtils.Dummies;
using PlayerRoles;
using UnityEngine;
using Logger = LabApi.Features.Console.Logger;

namespace SLOracle;

/// A server-side message recorder. The observer is a local sink, not a game client; this cannot
/// establish delivery, client tracking or audio playback. A locker case requires a real generated
/// SCP-127 pickup in a Locker and is explicitly marked absent if the chosen map has none.
internal static class Scp127Probe
{
    private sealed class Sink : NetworkConnectionToClient
    {
        internal Sink(int id) : base(id) { isReady = true; }
        protected override void SendToTransport(ArraySegment<byte> segment, int channelId = 0) { }
    }

    internal static IEnumerator<float> Record(string output, int seed, Action? shutdown)
    {
        ReferenceHub? dummy = null;
        Sink? sink = null;
        ItemPickupBase? dropped = null;
        string phase = "setup";
        var records = new List<(string phase, int frame, byte[] payload)>();
        Action<NetworkDiagnostics.MessageInfo> capture = info =>
        {
            if (info.message is not AutosyncMessage message) return;
            var writer = new NetworkWriter();
            writer.WriteAutosyncMessage(message);
            var bytes = writer.ToArray();
            if (bytes.Length >= 4 && bytes[2] == (byte)ItemType.GunSCP127)
                records.Add((phase, Time.frameCount, bytes));
        };
        try
        {
            dummy = DummyUtils.SpawnDummy("Oracle SCP-127") ?? throw new InvalidOperationException("Could not spawn dummy");
            dummy.roleManager.ServerSetRole(RoleTypeId.ClassD, RoleChangeReason.RemoteAdmin);
            for (int i = 0; i < 12; i++) yield return Timing.WaitForOneFrame;
            int sinkId = int.MaxValue - 127;
            sink = new Sink(sinkId);
            if (!NetworkServer.AddConnection(sink)) throw new InvalidOperationException("Could not add diagnostic sink");
            NetworkDiagnostics.OutMessageEvent += capture;
            phase = "admin_add";
            var item = dummy.inventory.ServerAddItem(ItemType.GunSCP127, ItemAddReason.AdminCommand)
                ?? throw new InvalidOperationException("Admin grant failed");
            ushort adminSerial = item.ItemSerial;
            for (int i = 0; i < 20; i++) yield return Timing.WaitForOneFrame;
            phase = "admin_equip";
            dummy.inventory.ServerSelectItem(adminSerial);
            for (int i = 0; i < 120; i++) yield return Timing.WaitForOneFrame;
            phase = "admin_drop";
            dropped = dummy.inventory.ServerDropItem(adminSerial);
            for (int i = 0; i < 10; i++) yield return Timing.WaitForOneFrame;
            if (dropped != null) { NetworkServer.Destroy(dropped.gameObject); dropped = null; }
            var lockerPickup = NetworkServer.spawned.Values
                .Select(identity => identity.GetComponent<ItemPickupBase>())
                .FirstOrDefault(p => p != null && p.Info.ItemId == ItemType.GunSCP127 && p.GetComponentInParent<Locker>() != null);
            // Unity objects compare equal to null after DestroySelf; preserve the result before
            // consuming the pickup so the report describes the scenario that actually ran.
            bool lockerFound = lockerPickup != null;
            ushort lockerSerial = 0;
            if (lockerPickup != null)
            {
                phase = "locker_pickup";
                lockerSerial = lockerPickup.Info.Serial;
                var picked = dummy.inventory.ServerAddItem(ItemType.GunSCP127, ItemAddReason.PickedUp, lockerSerial, lockerPickup);
                if (picked == null) throw new InvalidOperationException("Real locker pickup could not be added");
                lockerPickup.DestroySelf();
                for (int i = 0; i < 20; i++) yield return Timing.WaitForOneFrame;
                phase = "locker_equip";
                dummy.inventory.ServerSelectItem(lockerSerial);
                for (int i = 0; i < 120; i++) yield return Timing.WaitForOneFrame;
            }
            NetworkDiagnostics.OutMessageEvent -= capture;
            var json = new OraclePlugin.JsonWriter();
            json.BeginObject(); json.Key("format").String("sloracle-scp127-messages-v1");
            json.Key("game_version").String(GameCore.Version.VersionString);
            json.Key("seed").Number((long)seed);
            json.Key("observer").String("in-process transport sink, not a client");
            json.Key("admin_serial").Number((long)adminSerial);
            json.Key("locker_found").Bool(lockerFound);
            json.Key("locker_serial").Number((long)lockerSerial);
            json.Key("messages").BeginArray();
            foreach (var record in records)
            {
                json.BeginObject(); json.Key("phase").String(record.phase);
                json.Key("frame").Number((long)record.frame);
                json.Key("payload_base64").String(Convert.ToBase64String(record.payload)); json.EndObject();
            }
            json.EndArray().EndObject();
            File.WriteAllText(Path.Combine(output, "scp127-messages-v1.json"), json.ToString());
            Logger.Info("SLOracle: recorded SCP-127 server messages; locker found=" + lockerFound);
        }
        finally
        {
            NetworkDiagnostics.OutMessageEvent -= capture;
            if (sink != null) NetworkServer.RemoveConnection(sink.connectionId);
            if (dropped != null) NetworkServer.Destroy(dropped.gameObject);
            if (dummy != null) NetworkServer.Destroy(dummy.gameObject);
            shutdown?.Invoke();
        }
    }
}
