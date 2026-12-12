using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using MEC;
using Mirror;
using NetworkManagerUtils.Dummies;
using PlayerRoles;
using PlayerRoles.FirstPersonControl;
using RelativePositioning;
using UnityEngine;
using Logger = LabApi.Features.Console.Logger;

namespace SLOracle;

/// Drives the native server motor at its state input, through Unity's ordinary player loop.
/// A dummy does not run client prediction or exercise network message dispatch.
internal static class FpcProbe
{
    internal static IEnumerator<float> Record(string output, int seed, Action? shutdown)
    {
        short previousRate = ServerStatic.ServerTickrate;
        ReferenceHub? dummy = null;
        try
        {
            dummy = DummyUtils.SpawnDummy("Oracle FPC");
            if (dummy == null) throw new InvalidOperationException("Could not spawn Oracle FPC dummy.");
            dummy.roleManager.ServerSetRole(RoleTypeId.ClassD, RoleChangeReason.RemoteAdmin);
            for (int i = 0; i < 12; i++) yield return Timing.WaitForOneFrame;
            if (dummy.roleManager.CurrentRole is not IFpcRole role)
                throw new InvalidOperationException("Oracle dummy has no native FPC role.");
            var module = role.FpcModule;
            var motor = module.Motor;
            var spawn = motor.Position;
            var json = new OraclePlugin.JsonWriter();
            json.BeginObject();
            json.Key("format").String("sloracle-fpc-dummy-v1");
            json.Key("game_version").String(GameCore.Version.VersionString);
            json.Key("unity_version").String(Application.unityVersion);
            json.Key("seed").Number((long)seed);
            json.Key("cases").BeginArray();
            foreach (short rate in new short[] { 60, 120, 255 })
            {
                ServerStatic.ServerTickrate = rate;
                module.ServerOverridePosition(spawn);
                module.CurrentMovementState = PlayerMovementState.Walking;
                for (int i = 0; i < 12; i++) yield return Timing.WaitForOneFrame;
                var target = motor.Position;
                json.BeginObject();
                json.Key("target_tps").Number((long)rate);
                json.Key("start"); Vector(json, target);
                json.Key("samples").BeginArray();
                foreach (var phase in new[] { "walking", "sprint", "crouch", "stop", "fall" })
                {
                    float elapsed = 0;
                    if (phase == "fall")
                    {
                        target = motor.Position + 1.5f * Vector3.up;
                        module.ServerOverridePosition(target);
                    }
                    if (phase == "stop") target = motor.Position;
                    module.CurrentMovementState = phase == "sprint" ? PlayerMovementState.Sprinting
                        : phase == "crouch" ? PlayerMovementState.Crouching : PlayerMovementState.Walking;
                    while (elapsed < 0.6f)
                    {
                        float dt = Time.deltaTime;
                        if (phase == "walking") target += new Vector3(dt, 0, 0);
                        if (phase == "sprint") target += new Vector3(-2 * dt, 0, 0);
                        if (phase == "crouch") target += new Vector3(dt * 0.5f, 0, 0);
                        motor.ReceivedPosition = new RelativePosition(target);
                        motor.MovementDetected = phase != "stop" && phase != "fall";
                        yield return Timing.WaitForOneFrame;
                        elapsed += Time.deltaTime;
                        var claim = motor.ReceivedPosition;
                        json.BeginObject();
                        json.Key("phase").String(phase);
                        json.Key("network_time").Raw(NetworkTime.time.ToString("R", CultureInfo.InvariantCulture));
                        json.Key("dt").Float(Time.deltaTime);
                        json.Key("input_dt").Float(dt);
                        json.Key("target"); Vector(json, target);
                        json.Key("received"); Vector(json, claim.Position);
                        json.Key("position"); Vector(json, motor.Position);
                        json.Key("move_direction"); Vector(json, motor.MoveDirection);
                        json.Key("velocity"); Vector(json, motor.Velocity);
                        json.Key("grounded").Bool(module.CharController.isGrounded);
                        json.Key("movement_state").String(module.SyncMovementState.ToString());
                        json.Key("max_speed").Float(module.MaxMovementSpeed);
                        json.EndObject();
                    }
                }
                json.EndArray().EndObject();
            }
            json.EndArray().EndObject();
            File.WriteAllText(Path.Combine(output, "fpc-dummy-v1.json"), json.ToString());
            Logger.Info("SLOracle: recorded server FpcMotor on native dummy");
        }
        finally
        {
            ServerStatic.ServerTickrate = previousRate;
            if (dummy != null) NetworkServer.Destroy(dummy.gameObject);
            shutdown?.Invoke();
        }
    }

    private static void Vector(OraclePlugin.JsonWriter json, Vector3 v) =>
        json.BeginArray().Float(v.x).Float(v.y).Float(v.z).EndArray();

    /// Observes an authorized server-side toggle and follows the current pose as the dummy input.
    internal static IEnumerator<float> RecordNoclip(string output, int seed, Action? shutdown)
    {
        short previousRate = ServerStatic.ServerTickrate;
        ReferenceHub? dummy = null;
        try
        {
            dummy = DummyUtils.SpawnDummy("Oracle Noclip") ?? throw new InvalidOperationException("Could not spawn FPC dummy.");
            dummy.roleManager.ServerSetRole(RoleTypeId.ClassD, RoleChangeReason.RemoteAdmin);
            for (int i = 0; i < 12; i++) yield return Timing.WaitForOneFrame;
            if (dummy.roleManager.CurrentRole is not IFpcRole role)
                throw new InvalidOperationException("Oracle dummy requires a native FPC role.");
            var module = role.FpcModule;
            var motor = module.Motor;
            var spawn = motor.Position;
            FpcNoclip.PermitPlayer(dummy);
            var json = new OraclePlugin.JsonWriter();
            json.BeginObject();
            json.Key("format").String("sloracle-fpc-noclip-v1");
            json.Key("game_version").String(GameCore.Version.VersionString);
            json.Key("seed").Number((long)seed);
            json.Key("cases").BeginArray();
            foreach (short rate in new short[] { 60, 120, 255 })
            {
                ServerStatic.ServerTickrate = rate;
                module.ServerOverridePosition(spawn);
                module.Noclip.IsActive = true;
                motor.ReceivedPosition = new RelativePosition(spawn + Vector3.up * 1.5f);
                for (int i = 0; i < 12; i++) yield return Timing.WaitForOneFrame;
                json.BeginObject();
                json.Key("target_tps").Number((long)rate);
                json.Key("samples").BeginArray();
                double toggled = Time.realtimeSinceStartupAsDouble;
                SampleNoclip(json, module, toggled);
                module.Noclip.IsActive = false;
                while (Time.realtimeSinceStartupAsDouble - toggled < 2.65)
                {
                    motor.ReceivedPosition = new RelativePosition(motor.Position);
                    yield return Timing.WaitForOneFrame;
                    SampleNoclip(json, module, toggled);
                }
                json.EndArray().EndObject();
            }
            json.EndArray().EndObject();
            File.WriteAllText(Path.Combine(output, "fpc-noclip-v1.json"), json.ToString());
            Logger.Info("SLOracle: recorded the authorized native noclip exit and expiry");
        }
        finally
        {
            ServerStatic.ServerTickrate = previousRate;
            if (dummy != null)
            {
                FpcNoclip.UnpermitPlayer(dummy);
                NetworkServer.Destroy(dummy.gameObject);
            }
            shutdown?.Invoke();
        }
    }

    private static void SampleNoclip(OraclePlugin.JsonWriter json, FirstPersonMovementModule module, double toggled)
    {
        var motor = module.Motor;
        json.BeginObject();
        json.Key("elapsed").Raw((Time.realtimeSinceStartupAsDouble - toggled).ToString("R", CultureInfo.InvariantCulture));
        json.Key("dt").Float(Time.deltaTime);
        json.Key("active").Bool(module.Noclip.IsActive);
        json.Key("recently_active").Bool(module.Noclip.RecentlyActive);
        json.Key("grounded").Bool(module.CharController.isGrounded);
        json.Key("position"); Vector(json, motor.Position);
        json.Key("received"); Vector(json, motor.ReceivedPosition.Position);
        json.Key("velocity"); Vector(json, motor.Velocity);
        json.Key("move_direction"); Vector(json, motor.MoveDirection);
        json.EndObject();
    }
}
