using System;
using System.Collections.Generic;
using System.IO;
using MEC;
using UnityEngine;
using Logger = LabApi.Features.Console.Logger;

namespace SLOracle;

/// Synthetic, isolated inputs to the engine shipped with the dedicated server. This measures
/// CharacterController.Move, not FpcMotor or a real client. No Facility geometry is exported.
internal static class CharacterControllerProbe
{
    private static readonly Vector3 Origin = new(0f, 800f, 0f);
    private const float Height = 1.8f;
    private const float Radius = 0.3f;
    private const float Skin = 0.03f;
    private const float StepOffset = 0.3f;
    private const float SlopeLimit = 45f;

    internal static IEnumerator<float> Record(string output, bool quitWhenDone)
    {
        var json = new OraclePlugin.JsonWriter();
        short previousRate = ServerStatic.ServerTickrate;
        try
        {
        json.BeginObject();
        json.Key("format").String("sloracle-controller-v2");
        json.Key("game_version").String(GameCore.Version.VersionString);
        json.Key("unity_version").String(Application.unityVersion);
        json.Key("clock").String("one Move per Unity Update; input uses measured Time.deltaTime");
        json.Key("cases").BeginArray();
        foreach (int rate in new[] { 60, 120, 255 })
        {
            foreach (bool wall in new[] { false, true })
            {
                using var run = Run(json, rate, wall ? "wall_slide" : "free", wall, new Vector3(3f, 0f, 1f));
                while (run.MoveNext()) yield return run.Current;
            }
        }
        json.EndArray().EndObject();
        string path = Path.Combine(output, "controller-v2.json");
        File.WriteAllText(path, json.ToString());
        Logger.Info($"SLOracle: wrote independent CharacterController samples to {path}");
        }
        finally
        {
            ServerStatic.ServerTickrate = previousRate;
            if (quitWhenDone)
            {
                ServerConsole.AddOutputEntry(default(ServerOutput.ExitActionShutdownEntry));
                Timing.CallDelayed(2f, () => Shutdown.Quit());
            }
        }
    }

    private static IEnumerator<float> Run(OraclePlugin.JsonWriter json, int rate, string name, bool wall, Vector3 velocity)
    {
        var objects = new List<GameObject>();
        try
        {
            if (wall)
            {
                var barrier = new GameObject("oracle_wall");
                objects.Add(barrier);
                barrier.transform.position = Origin + new Vector3(3.5f, 1.5f, 0f);
                barrier.AddComponent<BoxCollider>().size = new Vector3(1f, 8f, 40f);
            }
            var actor = new GameObject("oracle_controller");
            objects.Add(actor);
            actor.transform.position = Origin + new Vector3(0f, 1.5f, 0f);
            var controller = actor.AddComponent<CharacterController>();
            controller.height = Height;
            controller.radius = Radius;
            controller.skinWidth = Skin;
            controller.stepOffset = StepOffset;
            controller.slopeLimit = SlopeLimit;
            controller.minMoveDistance = 0f;
            var contacts = actor.AddComponent<ControllerContactRecorder>();
            Physics.SyncTransforms();
            ServerStatic.ServerTickrate = (short)rate;
            for (int warmup = 0; warmup < 10; warmup++) yield return Timing.WaitForOneFrame;
            json.BeginObject();
            json.Key("name").String(name);
            json.Key("rate").Number((long)rate);
            json.Key("dt").Float(1f / rate);
            json.Key("capsule").BeginObject();
            json.Key("height").Float(Height);
            json.Key("radius").Float(Radius);
            json.Key("skin_width").Float(Skin);
            json.Key("step_offset").Float(StepOffset);
            json.Key("slope_limit").Float(SlopeLimit);
            json.EndObject();
            json.Key("start"); Vector(json, actor.transform.position - Origin);
            json.Key("boxes").BeginArray();
            if (wall)
            {
                json.BeginObject();
                json.Key("name").String("oracle_wall");
                json.Key("center"); Vector(json, new Vector3(3.5f, 1.5f, 0f));
                json.Key("size"); Vector(json, new Vector3(1f, 8f, 40f));
                json.EndObject();
            }
            json.EndArray();
            json.Key("samples").BeginArray();
            for (int tick = 0; tick < rate * 2; tick++)
            {
                float dt = Time.deltaTime;
                Vector3 before = actor.transform.position;
                Vector3 delta = velocity * dt;
                contacts.Items.Clear();
                CollisionFlags flags = controller.Move(delta);
                Vector3 after = actor.transform.position;
                json.BeginObject();
                json.Key("tick").Number((long)tick);
                json.Key("dt").Float(dt);
                json.Key("input"); Vector(json, delta);
                json.Key("position"); Vector(json, after - Origin);
                json.Key("velocity"); Vector(json, (after - before) / dt);
                json.Key("grounded").Bool(controller.isGrounded);
                json.Key("collision_flags").Number((long)flags);
                json.Key("contacts").BeginArray();
                foreach (var contact in contacts.Items)
                {
                    json.BeginObject();
                    json.Key("name").String(contact.name);
                    json.Key("normal"); Vector(json, contact.normal);
                    json.EndObject();
                }
                json.EndArray().EndObject();
                yield return Timing.WaitForOneFrame;
            }
            json.EndArray().EndObject();
        }
        finally
        {
            foreach (var obj in objects) UnityEngine.Object.DestroyImmediate(obj);
        }
    }

    private static void Vector(OraclePlugin.JsonWriter json, Vector3 value)
    {
        json.BeginArray().Float(value.x).Float(value.y).Float(value.z).EndArray();
    }
}

internal sealed class ControllerContactRecorder : MonoBehaviour
{
    internal readonly List<(string name, Vector3 normal)> Items = new();
    private void OnControllerColliderHit(ControllerColliderHit hit)
    {
        Items.Add((hit.collider.gameObject.name, hit.normal));
    }
}
