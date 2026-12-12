using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using Interactables.Interobjects.DoorUtils;
using MEC;
using UnityEngine;
using Logger = LabApi.Features.Console.Logger;

namespace SLOracle;

/// Records native animator and collider poses, not rendered client animation or network timing.
internal static class DoorAnimationProbe
{
    internal static IEnumerator<float> Record(string output, int seed, Action? shutdown)
    {
        short previousRate = ServerStatic.ServerTickrate;
        DoorVariant? door = null;
        bool previousTarget = false;
        try
        {
            door = DoorVariant.AllDoors.OrderBy(d => d.netId)
                .FirstOrDefault(d => d.name.Contains("LCZ BreakableDoor"));
            if (door == null) throw new InvalidOperationException("LCZ BreakableDoor not found in the generated facility");
            var animator = door.GetComponentInChildren<Animator>(true);
            if (animator == null) throw new InvalidOperationException("The selected door has no Animator");
            var colliders = door.GetComponentsInChildren<Collider>(true);
            if (colliders.Length == 0) throw new InvalidOperationException("The selected door has no colliders");
            var leaves = animator.GetComponentsInChildren<Transform>(true)
                .Where(t => t.name == "Door_Left_Group" || t.name == "Door_Right_Group").ToArray();
            if (leaves.Length != 2) throw new InvalidOperationException("The LCZ door leaf transforms were not found");
            previousTarget = door.TargetState;
            ServerStatic.ServerTickrate = 60;
            door.NetworkTargetState = false;
            for (int i = 0; i < 180; i++) yield return Timing.WaitForOneFrame;
            var json = new OraclePlugin.JsonWriter();
            json.BeginObject();
            json.Key("format").String("sloracle-door-animation-v1");
            json.Key("game_version").String(GameCore.Version.VersionString);
            json.Key("unity_version").String(Application.unityVersion);
            json.Key("seed").Number((long)seed);
            json.Key("door_name").String(door.name);
            json.Key("net_id").Number((long)door.netId);
            json.Key("door_root"); Pose(json, door.transform);
            json.Key("samples").BeginArray();
            foreach (var trial in new[] { ("open", true, 3f), ("close", false, 3f),
                ("open_interrupted", true, 0.45f), ("reverse_to_close", false, 3f),
                ("reopen", true, 3f), ("close_interrupted", false, 0.45f), ("reverse_to_open", true, 3f) })
            {
                bool opening = trial.Item2;
                door.NetworkTargetState = opening;
                float elapsed = 0f;
                while (elapsed < trial.Item3)
                {
                    yield return Timing.WaitForOneFrame;
                    elapsed += Time.deltaTime;
                    json.BeginObject();
                    json.Key("phase").String(trial.Item1);
                    json.Key("elapsed").Float(elapsed);
                    json.Key("dt").Float(Time.deltaTime);
                    json.Key("frame").Number((long)Time.frameCount);
                    json.Key("target_open").Bool(door.TargetState);
                    json.Key("exact_state").Float(door.GetExactState());
                    json.Key("layers").BeginArray();
                    for (int layer = 0; layer < animator.layerCount; layer++)
                    {
                        var state = animator.GetCurrentAnimatorStateInfo(layer);
                        json.BeginObject();
                        json.Key("layer").Number((long)layer);
                        json.Key("state_hash").Number((long)state.fullPathHash);
                        json.Key("normalized_time").Float(state.normalizedTime);
                        json.Key("transition").Bool(animator.IsInTransition(layer));
                        if (animator.IsInTransition(layer))
                        {
                            var next = animator.GetNextAnimatorStateInfo(layer);
                            json.Key("next_state_hash").Number((long)next.fullPathHash);
                            json.Key("next_normalized_time").Float(next.normalizedTime);
                            json.Key("transition_time").Float(animator.GetAnimatorTransitionInfo(layer).normalizedTime);
                        }
                        json.Key("clips").BeginArray();
                        foreach (var clip in animator.GetCurrentAnimatorClipInfo(layer))
                        {
                            json.BeginObject(); json.Key("name").String(clip.clip.name);
                            json.Key("weight").Float(clip.weight); json.EndObject();
                        }
                        json.EndArray().EndObject();
                    }
                    json.EndArray();
                    json.Key("leaves").BeginArray();
                    foreach (var leaf in leaves)
                    {
                        json.BeginObject(); json.Key("path").String(PathOf(leaf, door.transform));
                        json.Key("transform"); Pose(json, leaf); json.EndObject();
                    }
                    json.EndArray();
                    json.Key("colliders").BeginArray();
                    foreach (var collider in colliders)
                    {
                        json.BeginObject();
                        json.Key("path").String(PathOf(collider.transform, door.transform));
                        json.Key("type").String(collider.GetType().Name);
                        json.Key("enabled").Bool(collider.enabled);
                        json.Key("trigger").Bool(collider.isTrigger);
                        json.Key("transform"); Pose(json, collider.transform);
                        json.EndObject();
                    }
                    json.EndArray().EndObject();
                }
            }
            json.EndArray().EndObject();
            File.WriteAllText(Path.Combine(output, "door-animation-v1.json"), json.ToString());
            Logger.Info("SLOracle: recorded LCZ door animator and collider poses");
        }
        finally
        {
            if (door != null) door.NetworkTargetState = previousTarget;
            ServerStatic.ServerTickrate = previousRate;
            shutdown?.Invoke();
        }
    }

    internal static string PathOf(Transform current, Transform root)
    {
        var names = new List<string>();
        while (current != root && current != null) { names.Add(current.name); current = current.parent; }
        names.Reverse(); return string.Join("/", names);
    }

    internal static void Pose(OraclePlugin.JsonWriter json, Transform t)
    {
        json.BeginObject();
        json.Key("local_position"); Vector(json, t.localPosition);
        json.Key("local_rotation"); QuaternionValue(json, t.localRotation);
        json.Key("local_scale"); Vector(json, t.localScale);
        json.Key("world_position"); Vector(json, t.position);
        json.Key("world_rotation"); QuaternionValue(json, t.rotation);
        json.Key("world_scale"); Vector(json, t.lossyScale);
        json.EndObject();
    }
    private static void Vector(OraclePlugin.JsonWriter json, Vector3 v) => json.BeginArray().Float(v.x).Float(v.y).Float(v.z).EndArray();
    private static void QuaternionValue(OraclePlugin.JsonWriter json, Quaternion q) => json.BeginArray().Float(q.x).Float(q.y).Float(q.z).Float(q.w).EndArray();
}
