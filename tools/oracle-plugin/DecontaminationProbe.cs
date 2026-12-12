using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Reflection;
using CommandSystem.Commands.RemoteAdmin.Decontamination;
using GameCore;
using LightContainmentZoneDecontamination;
using MEC;
using Mirror;
using UnityEngine;
using Logger = LabApi.Features.Console.Logger;

namespace SLOracle;

/// Observes the original server's controller and SyncVar serializer on an isolated local server.
internal static class DecontaminationProbe
{
    private const BindingFlags InstanceFields = BindingFlags.Instance | BindingFlags.NonPublic | BindingFlags.Public;
    private static readonly FieldInfo NextPhase = typeof(DecontaminationController).GetField("_nextPhase", InstanceFields)!;
    private static readonly FieldInfo CurrentFunction = typeof(DecontaminationController).GetField("_curFunction", InstanceFields)!;
    private static readonly FieldInfo Stopped = typeof(DecontaminationController).GetField("_stopUpdating", InstanceFields)!;
    private static readonly FieldInfo Cooldown = typeof(DecontaminationController).GetField("_justJoinedCooldown", InstanceFields)!;
    private static readonly PropertyInfo Dirty = typeof(NetworkBehaviour).GetProperty("syncVarDirtyBits", InstanceFields)!;

    internal static IEnumerator<float> Record(string output, int seed, Action? shutdown)
    {
        var json = new OraclePlugin.JsonWriter();
        var controller = DecontaminationController.Singleton;
        var sender = new ServerConsoleSender();
        var noArgs = new ArraySegment<string>(Array.Empty<string>());
        bool startEnabled = Environment.GetEnvironmentVariable("SLORACLE_DECONTAMINATION_START") == "enabled";
        bool crossPhases = Environment.GetEnvironmentVariable("SLORACLE_DECONTAMINATION_BOUNDARIES") == "1";
        try
        {
            if (controller == null || RoundStart.RoundStarted)
                throw new InvalidOperationException("The decontamination probe requires a fresh lobby.");
            json.BeginObject();
            json.Key("format").String("sloracle-decontamination-v1");
            json.Key("game_version").String(GameCore.Version.VersionString);
            json.Key("seed").Number((long)seed);
            json.Key("samples").BeginArray();
            Sample(json, controller, "lobby");
            if (!startEnabled)
            {
                new DisableCommand().Execute(noArgs, sender, out _);
                Sample(json, controller, "disabled_in_lobby");
            }
            if (!CharacterClassManager.ForceRoundStart())
                throw new InvalidOperationException("The original server rejected round start.");
            for (int i = 0; i < 4; i++) yield return Timing.WaitForOneFrame;
            Sample(json, controller, startEnabled ? "round_started_enabled" : "round_started_disabled");
            if (crossPhases)
            {
                if (!startEnabled || controller.RoundStartTime <= 0)
                    throw new InvalidOperationException("The boundary probe requires an active countdown.");
                new DisableCommand().Execute(noArgs, sender, out _);
                Sample(json, controller, "disabled_before_boundaries");

                // Use the native TimeOffset property to cross authored phase deadlines without
                // waiting through a complete round or changing any phase definitions.
                controller.TimeOffset = controller.DecontaminationPhases[0].TimeTrigger + 1f;
                for (int i = 0; i < 4; i++) yield return Timing.WaitForOneFrame;
                Sample(json, controller, "disabled_after_first_boundary");
                var phases = controller.DecontaminationPhases;
                controller.TimeOffset = phases[phases.Length - 1].TimeTrigger + 1f;
                for (int i = 0; i < 4; i++) yield return Timing.WaitForOneFrame;
                Sample(json, controller, "disabled_after_final_boundary");

                new EnableCommand().Execute(noArgs, sender, out _);
                Sample(json, controller, "enabled_command_after_boundaries");
                for (int i = 1; i <= phases.Length + 2; i++)
                {
                    yield return Timing.WaitForOneFrame;
                    Sample(json, controller, $"enabled_frame_{i}");
                }
                json.EndArray().EndObject();
                File.WriteAllText(Path.Combine(output, "decontamination-boundaries-v1.json"), json.ToString());
                Logger.Info("SLOracle: recorded disabled decontamination boundary crossings");
                yield break;
            }
            if (!startEnabled)
            {
                new EnableCommand().Execute(noArgs, sender, out _);
                Sample(json, controller, "first_enable_command");
                for (int i = 0; i < 4; i++) yield return Timing.WaitForOneFrame;
                Sample(json, controller, "first_enable_after_update");
            }

            for (int i = 1; i <= 2; i++)
            {
                new DisableCommand().Execute(noArgs, sender, out _);
                Sample(json, controller, $"disable_{i}_command");
                for (int frame = 0; frame < 4; frame++) yield return Timing.WaitForOneFrame;
                new EnableCommand().Execute(noArgs, sender, out _);
                Sample(json, controller, $"enable_{i}_command");
                for (int frame = 0; frame < 4; frame++) yield return Timing.WaitForOneFrame;
                Sample(json, controller, $"enable_{i}_after_update");
            }
            new ForceCommand().Execute(noArgs, sender, out _);
            Sample(json, controller, "force_command");
            for (int i = 0; i < 4; i++) yield return Timing.WaitForOneFrame;
            new EnableCommand().Execute(noArgs, sender, out _);
            Sample(json, controller, "enable_after_force");
            json.EndArray().EndObject();
            var file = startEnabled ? "decontamination-enabled-v1.json" : "decontamination-v1.json";
            File.WriteAllText(Path.Combine(output, file), json.ToString());
            Logger.Info("SLOracle: recorded the original decontamination clock and SyncVars");
        }
        finally
        {
            shutdown?.Invoke();
        }
    }

    private static void Sample(OraclePlugin.JsonWriter json, DecontaminationController controller, string step)
    {
        var initial = new NetworkWriter();
        var delta = new NetworkWriter();
        controller.SerializeSyncVars(initial, true);
        controller.SerializeSyncVars(delta, false);
        int nextPhase = (int)NextPhase.GetValue(controller);
        bool stopped = (bool)Stopped.GetValue(controller);
        json.BeginObject();
        json.Key("step").String(step);
        json.Key("server_realtime").Raw(Number(Time.realtimeSinceStartupAsDouble));
        json.Key("network_time").Raw(Number(NetworkTime.time));
        json.Key("round_timer").Number((long)RoundStart.singleton.Timer);
        json.Key("round_start").Raw(Number(controller.RoundStartTime));
        json.Key("override").Number((long)controller.DecontaminationOverride);
        json.Key("time_offset").Float(controller.TimeOffset);
        json.Key("effective_time").Raw(Number(DecontaminationController.GetServerTime));
        json.Key("announcement_cooldown").Float((float)Cooldown.GetValue(controller));
        json.Key("is_decontaminating").Bool(controller.IsDecontaminating);
        json.Key("current_function").Number(Convert.ToInt64(CurrentFunction.GetValue(controller)));
        json.Key("next_phase").Number((long)nextPhase);
        json.Key("next_phase_network_time");
        json.Raw(!stopped && controller.RoundStartTime > 0 && nextPhase < controller.DecontaminationPhases.Length
            ? Number(controller.RoundStartTime + controller.DecontaminationPhases[nextPhase].TimeTrigger - controller.TimeOffset)
            : "null");
        json.Key("dirty_mask").Number((ulong)Dirty.GetValue(controller));
        json.Key("initial_syncvars_base64").String(Convert.ToBase64String(initial.ToArray()));
        json.Key("delta_syncvars_base64").String(Convert.ToBase64String(delta.ToArray()));
        json.EndObject();
    }

    private static string Number(double value) => value.ToString("R", CultureInfo.InvariantCulture);
}
