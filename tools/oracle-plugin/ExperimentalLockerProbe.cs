using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using MapGeneration.Distributors;
using MEC;
using UnityEngine;
using Logger = LabApi.Features.Console.Logger;

namespace SLOracle;

/// Records actual generated Experimental Weapon Locker poses; this is a server-side probe.
internal static class ExperimentalLockerProbe
{
    internal static IEnumerator<float> Record(string output, int seed, Action? shutdown)
    {
        short previousRate = ServerStatic.ServerTickrate;
        try
        {
            var locker = UnityEngine.Object.FindObjectsByType<ExperimentalWeaponLocker>(FindObjectsSortMode.None)
                .OrderBy(x => x.netId).FirstOrDefault();
            if (locker == null) throw new InvalidOperationException("No generated Experimental Weapon Locker");
            var chamber = locker.GetComponentsInChildren<LockerChamber>(true).FirstOrDefault(x => x.AnimatorSet);
            if (chamber == null) throw new InvalidOperationException("No animated experimental locker chamber");
            var animator = chamber.GetComponent<Animator>() ?? chamber.GetComponentInChildren<Animator>(true);
            if (animator == null) throw new InvalidOperationException("Experimental locker Animator not found");
            var transforms = animator.GetComponentsInChildren<Transform>(true);
            var colliders = locker.GetComponentsInChildren<Collider>(true);
            ServerStatic.ServerTickrate = 60;
            chamber.SetDoor(false, null);
            for (int i = 0; i < 180; i++) yield return Timing.WaitForOneFrame;
            var json = new OraclePlugin.JsonWriter();
            json.BeginObject(); json.Key("format").String("sloracle-experimental-locker-v1");
            json.Key("game_version").String(GameCore.Version.VersionString);
            json.Key("unity_version").String(Application.unityVersion);
            json.Key("seed").Number((long)seed);
            json.Key("name").String(locker.name);
            json.Key("net_id").Number((long)locker.netId);
            json.Key("chamber_path").String(DoorAnimationProbe.PathOf(chamber.transform, locker.transform));
            json.Key("root"); DoorAnimationProbe.Pose(json, locker.transform);
            json.Key("samples").BeginArray();
            foreach (var trial in new[] { ("open", true), ("close", false) })
            {
                chamber.SetDoor(trial.Item2, null);
                float elapsed = 0f;
                while (elapsed < 5f)
                {
                    yield return Timing.WaitForOneFrame;
                    elapsed += Time.deltaTime;
                    json.BeginObject(); json.Key("phase").String(trial.Item1);
                    json.Key("elapsed").Float(elapsed); json.Key("dt").Float(Time.deltaTime);
                    json.Key("frame").Number((long)Time.frameCount);
                    var state = animator.GetCurrentAnimatorStateInfo(0);
                    json.Key("state_hash").Number((long)state.fullPathHash);
                    json.Key("normalized_time").Float(state.normalizedTime);
                    json.Key("transition").Bool(animator.IsInTransition(0));
                    json.Key("clips").BeginArray();
                    foreach (var clip in animator.GetCurrentAnimatorClipInfo(0))
                    { json.BeginObject(); json.Key("name").String(clip.clip.name); json.Key("weight").Float(clip.weight); json.EndObject(); }
                    json.EndArray(); json.Key("transforms").BeginArray();
                    foreach (var t in transforms)
                    { json.BeginObject(); json.Key("path").String(DoorAnimationProbe.PathOf(t, locker.transform)); json.Key("pose"); DoorAnimationProbe.Pose(json, t); json.EndObject(); }
                    json.EndArray(); json.Key("colliders").BeginArray();
                    foreach (var c in colliders)
                    { json.BeginObject(); json.Key("path").String(DoorAnimationProbe.PathOf(c.transform, locker.transform)); json.Key("type").String(c.GetType().Name); json.Key("enabled").Bool(c.enabled); json.Key("trigger").Bool(c.isTrigger); json.Key("pose"); DoorAnimationProbe.Pose(json, c.transform); json.EndObject(); }
                    json.EndArray().EndObject();
                }
            }
            json.EndArray().EndObject();
            File.WriteAllText(Path.Combine(output, "experimental-locker-v1.json"), json.ToString());
            Logger.Info("SLOracle: recorded Experimental Weapon Locker poses");
        }
        finally { ServerStatic.ServerTickrate = previousRate; shutdown?.Invoke(); }
    }
}
