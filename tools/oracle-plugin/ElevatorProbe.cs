using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using Interactables;
using Interactables.Interobjects;
using Interactables.Interobjects.DoorUtils;
using MEC;
using Mirror;
using UnityEngine;
using Logger = LabApi.Features.Console.Logger;

namespace SLOracle;

/// Local oracle dump of runtime-assigned panels and chamber SyncVar inputs.
internal static class ElevatorProbe
{
    internal static void Record(string output, int seed)
    {
        var json = new OraclePlugin.JsonWriter();
        json.BeginObject();
        json.Key("format").String("sloracle-elevators-v1");
        json.Key("game_version").String(GameCore.Version.VersionString);
        json.Key("seed").Number((long)seed);
        json.Key("chambers").BeginArray();
        foreach (var chamber in ElevatorChamber.AllChambers)
        {
            if (chamber == null) continue;
            json.BeginObject();
            json.Key("net_id").Number((ulong)chamber.netId);
            json.Key("asset_id").Number((ulong)chamber.netIdentity.assetId);
            json.Key("group").Number((long)chamber.AssignedGroup);
            json.Key("destination").Number((long)chamber.DestinationLevel);
            json.Key("sequence").String(chamber.CurSequence.ToString());
            json.Key("ready").Bool(chamber.IsReadyForUserInput);
            json.Key("door_count").Number((long)chamber.FloorDoors.Count);
            json.EndObject();
        }
        json.EndArray();
        json.Key("panels").BeginArray();
        foreach (var panel in ElevatorPanel.AllPanels)
        {
            if (panel == null) continue;
            var chamber = panel.AssignedChamber;
            var target = panel.Target as NetworkBehaviour;
            var door = panel.Target as ElevatorDoor;
            var owner = panel.GetComponentInParent<NetworkIdentity>();
            Vector3 point = panel.transform.position + panel.transform.TransformDirection(panel.VerificationOffset);
            json.BeginObject();
            json.Key("object").String(panel.gameObject.name);
            json.Key("collider_id").Number((long)panel.ColliderId);
            json.Key("target_net_id").Number((ulong)(target == null ? 0u : target.netId));
            json.Key("target_type").String(target == null ? null : target.GetType().FullName);
            json.Key("owner_net_id").Number((ulong)(owner == null ? 0u : owner.netId));
            json.Key("chamber_net_id").Number((ulong)(chamber == null ? 0u : chamber.netId));
            json.Key("group").Number((long)(chamber == null ? -1 : (int)chamber.AssignedGroup));
            json.Key("locks").Number((long)(door == null ? -1 : door.ActiveLocks));
            json.Key("position"); Vector(json, panel.transform.position);
            json.Key("verification_point"); Vector(json, point);
            json.Key("chamber_local_point");
            if (chamber == null) json.Raw("null");
            else Vector(json, chamber.transform.InverseTransformPoint(point));
            bool registered = panel.Target is IInteractable interactable
                && InteractableCollider.TryGetCollider(interactable, panel.ColliderId, out var found)
                && found == panel;
            json.Key("registered").Bool(registered);
            json.EndObject();
        }
        json.EndArray().EndObject();
        string path = Path.Combine(output, "elevators-v1.json");
        File.WriteAllText(path, json.ToString());
        Logger.Info($"SLOracle: wrote elevator panel snapshot to {path}");
    }

    private static void Vector(OraclePlugin.JsonWriter json, Vector3 value)
    {
        json.BeginArray().Float(value.x).Float(value.y).Float(value.z).EndArray();
    }

    internal static IEnumerator<float> RecordTransitions(string output, int seed, Action? shutdown)
    {
        try
        {
            var chambers = ElevatorChamber.AllChambers.Where(chamber => chamber != null).ToArray();
            var travelers = chambers.Where(chamber => chamber.FloorDoors.Count > 1).ToArray();
            var previous = new Dictionary<ElevatorChamber, (ElevatorChamber.ElevatorSequence, bool)>();
            var traveled = new HashSet<ElevatorChamber>();
            var json = new OraclePlugin.JsonWriter();
            json.BeginObject();
            json.Key("format").String("sloracle-elevator-transitions-v1");
            json.Key("game_version").String(GameCore.Version.VersionString);
            json.Key("seed").Number((long)seed);
            json.Key("samples").BeginArray();
            foreach (var chamber in chambers)
            {
                SampleTransition(json, chamber, "initial");
                bool alreadyLocked = chamber.FloorDoors.Any(door => (door.ActiveLocks & (ushort)DoorLockReason.AdminCommand) != 0);
                if (alreadyLocked) continue;
                chamber.ServerLockAllDoors(DoorLockReason.AdminCommand, true);
                SampleTransition(json, chamber, "locked");
                chamber.ServerLockAllDoors(DoorLockReason.AdminCommand, false);
                SampleTransition(json, chamber, "unlocked");
            }
            foreach (var chamber in travelers)
            {
                chamber.ServerSetDestination(chamber.NextLevel, false);
                SampleTransition(json, chamber, "requested");
            }
            var timeout = NetworkTime.time + 30.0;
            do
            {
                yield return Timing.WaitForOneFrame;
                foreach (var chamber in travelers)
                {
                    var state = (chamber.CurSequence, chamber.IsReadyForUserInput);
                    if (!chamber.IsReadyForUserInput) traveled.Add(chamber);
                    if (previous.TryGetValue(chamber, out var seen) && seen == state) continue;
                    previous[chamber] = state;
                    SampleTransition(json, chamber, "transition");
                }
            } while ((traveled.Count != travelers.Length || travelers.Any(chamber => !chamber.IsReadyForUserInput))
                     && NetworkTime.time < timeout);
            json.EndArray();
            json.Key("completed").Bool(traveled.Count == travelers.Length && travelers.All(chamber => chamber.IsReadyForUserInput));
            json.EndObject();
            File.WriteAllText(Path.Combine(output, "elevator-transitions-v1.json"), json.ToString());
            Logger.Info("SLOracle: recorded elevator locks and travel transitions");
        }
        finally
        {
            shutdown?.Invoke();
        }
    }

    private static void SampleTransition(OraclePlugin.JsonWriter json, ElevatorChamber chamber, string step)
    {
        var initial = new NetworkWriter();
        var delta = new NetworkWriter();
        chamber.SerializeSyncVars(initial, true);
        chamber.SerializeSyncVars(delta, false);
        json.BeginObject();
        json.Key("step").String(step);
        json.Key("network_time").Raw(NetworkTime.time.ToString("R", CultureInfo.InvariantCulture));
        json.Key("net_id").Number((ulong)chamber.netId);
        json.Key("group").String(chamber.AssignedGroup.ToString());
        json.Key("destination").Number((long)chamber.DestinationLevel);
        json.Key("sequence").String(chamber.CurSequence.ToString());
        json.Key("ready").Bool(chamber.IsReadyForUserInput);
        json.Key("initial_syncvars_base64").String(Convert.ToBase64String(initial.ToArray()));
        json.Key("delta_syncvars_base64").String(Convert.ToBase64String(delta.ToArray()));
        json.Key("doors").BeginArray();
        foreach (var door in chamber.FloorDoors)
        {
            initial.Reset();
            delta.Reset();
            door.SerializeSyncVars(initial, true);
            door.SerializeSyncVars(delta, false);
            json.BeginObject();
            json.Key("net_id").Number((ulong)door.netId);
            json.Key("locks").Number((long)door.ActiveLocks);
            json.Key("initial_syncvars_base64").String(Convert.ToBase64String(initial.ToArray()));
            json.Key("delta_syncvars_base64").String(Convert.ToBase64String(delta.ToArray()));
            json.EndObject();
        }
        json.EndArray().EndObject();
    }
}
