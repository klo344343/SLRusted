using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using CustomPlayerEffects;
using MEC;
using Mirror;
using NetworkManagerUtils.Dummies;
using PlayerRoles;
using PlayerRoles.FirstPersonControl;
using RelativePositioning;
using UnityEngine;
using Logger = LabApi.Features.Console.Logger;

namespace SLOracle;

/// Native FpcMotor with controlled positions and a removable box. This deliberately bypasses
/// FPC packet delivery and does not represent original-client prediction or door animation.
internal static class FpcContactProbe
{
    private sealed class Sample
    {
        internal int frame, claimFrame;
        internal string phase = "";
        internal byte intensity;
        internal float dt, speed;
        internal double time, claimTime;
        internal Vector3 before, after, requested, target;
        internal CollisionFlags flags;
        internal List<(string path, int instance, int layer, Vector3 normal)> contacts = new();
    }

    internal static IEnumerator<float> Record(string output, int seed, Action? shutdown)
    {
        short previousRate = ServerStatic.ServerTickrate;
        ReferenceHub? dummy = null;
        GameObject? floor = null, wall = null;
        try
        {
            dummy = DummyUtils.SpawnDummy("Oracle FPC contacts") ?? throw new InvalidOperationException("Could not spawn dummy");
            dummy.roleManager.ServerSetRole(RoleTypeId.ClassD, RoleChangeReason.RemoteAdmin);
            for (int i = 0; i < 12; i++) yield return Timing.WaitForOneFrame;
            if (dummy.roleManager.CurrentRole is not IFpcRole role) throw new InvalidOperationException("Dummy has no FPC role");
            var module = role.FpcModule;
            var motor = module.Motor;
            var controller = module.CharController;
            // Stay near registered network waypoints so RelativePosition remains representable.
            var origin = motor.Position + Vector3.up * 10f;
            var recorder = controller.gameObject.AddComponent<FpcContactRecorder>();
            var samples = new List<Sample>();
            Sample? pending = null;
            string phase = "setup";
            byte intensity = 0;
            int claimFrame = -1;
            double claimTime = 0;
            Action complete = () =>
            {
                if (pending == null) return;
                pending.after = motor.Position;
                pending.flags = controller.collisionFlags;
                pending.contacts = recorder.Items.ToList();
                samples.Add(pending);
                pending = null;
            };
            Action<Vector3> beforeMove = delta =>
            {
                complete();
                recorder.Items.Clear();
                pending = new Sample { frame = Time.frameCount, claimFrame = claimFrame, claimTime = claimTime, phase = phase, intensity = intensity,
                    dt = Time.deltaTime, time = NetworkTime.time, speed = module.MaxMovementSpeed,
                    before = motor.Position, target = motor.ReceivedPosition.Position, requested = delta };
            };
            motor.OnBeforeMove += beforeMove;
            floor = GameObject.CreatePrimitive(PrimitiveType.Cube);
            floor.name = "oracle_floor";
            floor.transform.position = origin + new Vector3(0f, -0.5f, 0f);
            floor.transform.localScale = new Vector3(80f, 1f, 80f);
            wall = GameObject.CreatePrimitive(PrimitiveType.Cube);
            wall.name = "oracle_barrier";
            wall.transform.position = origin + new Vector3(4f, 2f, 0f);
            wall.transform.localScale = new Vector3(0.5f, 4f, 10f);
            Physics.SyncTransforms();
            ServerStatic.ServerTickrate = short.TryParse(Environment.GetEnvironmentVariable("SLORACLE_FPC_RATE"), out var requestedRate)
                && requestedRate > 0 ? requestedRate : (short)60;
            foreach (byte stacks in new byte[] { 0, 3 })
            {
                // Finish the previous frame before teleporting for the next case.
                complete();
                intensity = stacks;
                dummy.playerEffectsController.ChangeState<Scp207>(stacks);
                wall.SetActive(true);
                module.ServerOverridePosition(origin + Vector3.up);
                motor.ReceivedPosition = new RelativePosition(origin + Vector3.up);
                claimFrame = Time.frameCount; claimTime = NetworkTime.time;
                module.CurrentMovementState = PlayerMovementState.Sprinting;
                phase = "settle";
                for (int i = 0; i < 30; i++) yield return Timing.WaitForOneFrame;
                Vector3 target = motor.Position;
                foreach (string step in new[] { "approach", "contact", "released", "stationary" })
                {
                    phase = step;
                    if (step == "released") { wall.SetActive(false); Physics.SyncTransforms(); }
                    float elapsed = 0f;
                    float duration = step == "approach" ? 0.55f : step == "contact" ? 0.25f : 0.8f;
                    while (elapsed < duration)
                    {
                        if (step != "stationary") target += Vector3.right * (module.MaxMovementSpeed * Time.deltaTime);
                        motor.ReceivedPosition = new RelativePosition(target);
                        claimFrame = Time.frameCount; claimTime = NetworkTime.time;
                        motor.MovementDetected = step != "stationary";
                        yield return Timing.WaitForOneFrame;
                        elapsed += Time.deltaTime;
                    }
                }
            }
            motor.OnBeforeMove -= beforeMove;
            complete();
            var json = new OraclePlugin.JsonWriter();
            json.BeginObject();
            json.Key("format").String("sloracle-fpc-contacts-v1");
            json.Key("game_version").String(GameCore.Version.VersionString);
            json.Key("unity_version").String(Application.unityVersion);
            json.Key("seed").Number((long)seed);
            json.Key("network_path").String("not exercised: direct ReceivedPosition assignment");
            json.Key("fixture_origin"); Vector(json, origin);
            json.Key("barrier_center"); Vector(json, origin + new Vector3(4f, 2f, 0f));
            json.Key("barrier_size"); Vector(json, new Vector3(0.5f, 4f, 10f));
            json.Key("capsule").BeginObject();
            json.Key("radius").Float(controller.radius); json.Key("height").Float(controller.height);
            json.Key("skin_width").Float(controller.skinWidth); json.Key("step_offset").Float(controller.stepOffset);
            json.Key("slope_limit").Float(controller.slopeLimit); json.Key("center"); Vector(json, controller.center);
            json.Key("min_move_distance").Float(controller.minMoveDistance);
            json.Key("detect_collisions").Bool(controller.detectCollisions);
            json.Key("default_contact_offset").Float(Physics.defaultContactOffset);
            json.EndObject();
            json.Key("samples").BeginArray();
            foreach (var sample in samples)
            {
                json.BeginObject();
                json.Key("phase").String(sample.phase); json.Key("frame").Number((long)sample.frame);
                json.Key("claim_frame").Number((long)sample.claimFrame);
                json.Key("claim_network_time").Raw(sample.claimTime.ToString("R", System.Globalization.CultureInfo.InvariantCulture));
                json.Key("network_time").Raw(sample.time.ToString("R", System.Globalization.CultureInfo.InvariantCulture));
                json.Key("dt").Float(sample.dt); json.Key("speed").Float(sample.speed);
                json.Key("scp207_intensity").Number((long)sample.intensity);
                json.Key("before"); Vector(json, sample.before); json.Key("after"); Vector(json, sample.after);
                json.Key("received"); Vector(json, sample.target); json.Key("move"); Vector(json, sample.requested);
                json.Key("collision_flags").Number((long)sample.flags);
                json.Key("contacts").BeginArray();
                foreach (var contact in sample.contacts)
                {
                    json.BeginObject(); json.Key("collider").String(contact.path);
                    json.Key("instance_id").Number((long)contact.instance);
                    json.Key("layer").Number((long)contact.layer);
                    json.Key("normal"); Vector(json, contact.normal); json.EndObject();
                }
                json.EndArray().EndObject();
            }
            json.EndArray().EndObject();
            File.WriteAllText(Path.Combine(output, "fpc-contacts-v1.json"), json.ToString());
            Logger.Info("SLOracle: recorded native FPC contact and recovery samples");
        }
        finally
        {
            if (dummy != null) NetworkServer.Destroy(dummy.gameObject);
            if (wall != null) UnityEngine.Object.Destroy(wall);
            if (floor != null) UnityEngine.Object.Destroy(floor);
            ServerStatic.ServerTickrate = previousRate;
            shutdown?.Invoke();
        }
    }

    private static void Vector(OraclePlugin.JsonWriter json, Vector3 v) => json.BeginArray().Float(v.x).Float(v.y).Float(v.z).EndArray();
}

internal sealed class FpcContactRecorder : MonoBehaviour
{
    internal readonly List<(string path, int instance, int layer, Vector3 normal)> Items = new();
    private void OnControllerColliderHit(ControllerColliderHit hit)
    {
        var names = new List<string>();
        for (var t = hit.collider.transform; t != null; t = t.parent) names.Add(t.name);
        names.Reverse();
        Items.Add((string.Join("/", names), hit.collider.GetInstanceID(), hit.collider.gameObject.layer, hit.normal));
    }
}
