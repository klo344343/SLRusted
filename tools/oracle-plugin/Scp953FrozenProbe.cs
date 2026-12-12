#if SLORACLE_15
using System;
using System.Collections.Generic;
using System.IO;
using System.Reflection;
using MEC;
using Mirror;
using NetworkManagerUtils.Dummies;
using PlayerRoles;
using PlayerRoles.FirstPersonControl;
using PlayerRoles.PlayableScps.Scp953;
using PlayerRoles.PlayableScps.Scp953.Disguises;
using PlayerRoles.Ragdolls;
using PlayerStatsSystem;
using RelativePositioning;
using UnityEngine;
using UserSettings;
using UserSettings.VideoSettings;
using Logger = LabApi.Features.Console.Logger;

namespace SLOracle;

/// Opt-in, local 15.0 reference capture. Calls the normal server grapple initializer with
/// two fixture dummies. Does not construct a hit packet or assign a fate, serial or pose.
internal static class Scp953FrozenProbe
{
    private static readonly Type MessageType =
        typeof(Scp953GrapplePhysicsSynchronizer).GetNestedType("NewConnectionSpawnMessage", BindingFlags.NonPublic)
        ?? throw new InvalidOperationException("Native newcomer message unavailable");
    private static readonly MethodInfo Serialize = MessageType.GetMethod("Serialize", new[] { typeof(NetworkWriter) })
        ?? throw new InvalidOperationException("Native newcomer serializer unavailable");

    private static byte[] SerializeNative(object value)
    {
        var writer = new NetworkWriter();
        Serialize.Invoke(value, new object[] { writer });
        return writer.ToArray();
    }
    private static void V(OraclePlugin.JsonWriter j, Vector3 v) =>
        j.BeginArray().Float(v.x).Float(v.y).Float(v.z).EndArray();
    private static void Q(OraclePlugin.JsonWriter j, Quaternion q) =>
        j.BeginArray().Float(q.x).Float(q.y).Float(q.z).Float(q.w).EndArray();
    private static string Hex(byte[] bytes) => BitConverter.ToString(bytes).Replace("-", "").ToLowerInvariant();
    private static void Need(bool condition, string reason)
    {
        if (!condition) throw new InvalidOperationException(reason);
    }
    private static void Sample(OraclePlugin.JsonWriter scene, string phase, Scp953GrapplePhysicsSimulator sim, string output)
    {
        var j = new OraclePlugin.JsonWriter();
        var t = sim.PhysicsDestroyed ? sim.transform : sim.RootRigidbody.transform;
        var pos = t.position; var rot = t.rotation; var rel = new RelativePosition(pos);
        // Diagnostics when a physical trajectory legitimately crosses a waypoint boundary.
        // This is not a capture/pass: the positive frozen nonidentity assertion below remains mandatory.
        Logger.Info("[grapple oracle stage] " + phase + " waypoint=" + rel.WaypointId + " root=" + pos +
            " frame-angle=" + Quaternion.Angle(rot,WaypointBase.GetRelativeRotation(rel.WaypointId,rot)));
        Need(!rel.OutOfRange, "simulator root outside native representable coordinates");
        Need(Scp953GrapplePhysicsSimulator.Instances.Count == 1, "expected one native simulator");
        j.BeginObject().Key("phase").String(phase).Key("fate").String(sim.VictimsFate.ToString())
            .Key("frozen").Bool(sim.PhysicsDestroyed).Key("simulator_serial").Number((long)sim.SyncSerial)
            .Key("ragdoll_serial").Number((long)sim.VictimRagdollSerial).Key("root_world");
        V(j,pos); j.Key("root_rotation"); Q(j,rot);
        j.Key("waypoint_world_rotation"); Q(j, WaypointBase.GetWorldRotation(rel.WaypointId, Quaternion.identity));
        j.Key("waypoint_id").Number((long)rel.WaypointId).Key("position_i16").BeginArray()
            .Number((long)rel.PositionX).Number((long)rel.PositionY).Number((long)rel.PositionZ).EndArray();
        j.Key("relative_rotation"); Q(j,WaypointBase.GetRelativeRotation(rel.WaypointId, rot));
        j.Key("native_new_connection_payload_hex").String(Hex(SerializeNative(Activator.CreateInstance(MessageType)!))).EndObject();
        string json=j.ToString();
        scene.Raw(json);
        // Keep measured phase observations even if a later strict requirement fails.
        // These files never establish a non-dummy observer send or a positive freeze.
        if (Environment.GetEnvironmentVariable("SLORACLE_SCP953_LAYOUT") == "rotated-elevator")
            File.WriteAllText(Path.Combine(output,"serializer-only-" + phase + ".json"),json);
    }
    public static IEnumerator<float> Record(string output, int seed, Action? done)
    {
        using (var inner = Run(output, seed))
        {
            for (;;)
            {
                bool more;
                try { more = inner.MoveNext(); }
                catch (Exception ex)
                {
                    File.WriteAllText(Path.Combine(output,"grapple-error.txt"), ex.ToString());
                    Logger.Error("[grapple oracle] " + ex.Message);
                    break;
                }
                if (!more) break;
                yield return inner.Current;
            }
        }
        done?.Invoke();
    }
    private static IEnumerator<float> Run(string output, int seed)
    {
        Need(NetworkServer.active && GameCore.Version.VersionString.StartsWith("15.0."), "requires native 15.0 server");
        bool rotated = Environment.GetEnvironmentVariable("SLORACLE_SCP953_LAYOUT") == "rotated-elevator";
        Scp953RigFixedProbe? tickProbe = null;
        ReferenceHub? attacker = null, victim = null, prior = null;
        ushort? priorBody = null;
        ushort? realCorpse = null;
        string? actualSend = null;
        int actualSendCount = 0;
        bool watchNewcomer = false;
        void ObserveRagdoll(ReferenceHub owner, BasicRagdoll rag)
        {
            if (rag is AutoHumanRagdoll human)
            {
                if (owner == prior) priorBody = human.Info.Serial;
                if (owner == victim) realCorpse = human.Info.Serial;
            }
        }
        void ObserveSend(NetworkDiagnostics.MessageInfo info)
        {
            if (!watchNewcomer || info.message.GetType() != MessageType) return;
            actualSend = Hex(SerializeNative(info.message)); actualSendCount += info.count;
        }
        RagdollManager.ServerOnRagdollCreated += ObserveRagdoll;
        NetworkDiagnostics.OutMessageEvent += ObserveSend;
        try
        {
            attacker = DummyUtils.SpawnDummy("Oracle grapple SCP");
            victim = DummyUtils.SpawnDummy("Oracle grapple human");
            Need(attacker != null && victim != null, "dummy creation failed");
            attacker!.roleManager.ServerSetRole(RoleTypeId.Scp953, RoleChangeReason.RemoteAdmin);
            victim!.roleManager.ServerSetRole(RoleTypeId.ClassD, RoleChangeReason.RemoteAdmin);
            for (int i=0; i<10; i++) yield return Timing.WaitForOneFrame;
            var scp = (Scp953Role)attacker.roleManager.CurrentRole;
            var humanRole = (IFpcRole)victim.roleManager.CurrentRole;
            var h = humanRole.FpcModule.Position;
            var a = h + new Vector3(0f,0f,-1f);
            int selectedCabin = -1; float bestMargin = -1f;
            if (rotated)
            {
                // Pick an existing, actually rotated native cabin with a walkable floor
                // for both actors; don't rotate a facility/waypoint just to pass the check.
                bool found = false;
                for (int index=1; index<255; index++)
                {
                    if (!WaypointBase.TryGetWaypoint<ElevatorWaypoint>((byte)index, out var wp)) continue;
                    if (Quaternion.Angle(Quaternion.identity, wp.GetWorldspaceRotation(Quaternion.identity)) < 30f) continue;
                    var bounds = wp.Elevator.WorldspaceBounds;
                    Vector3 middle = bounds.Origin;
                    if (!Physics.Raycast(middle + Vector3.up * 0.1f,Vector3.down,out var hit,8f) || hit.normal.y<0.7f) continue;
                    Vector3 across = wp.WaypointTransform.right * 0.4f;
                    Vector3 bh = hit.point + Vector3.up * 0.94f + across;
                    Vector3 ba = hit.point + Vector3.up * 0.94f - across;
                    if (new RelativePosition(bh).WaypointId != index || new RelativePosition(ba).WaypointId != index) continue;
                    // Select a real cabin with the largest walkable in-waypoint area;
                    // a standing capsule can be in-bounds even when its feet are not.
                    float margin = 0f;
                    Vector3 feet = hit.point + Vector3.up * 0.10f;
                    for (int ring=0;ring<=4;ring++) {
                        float radius=ring*0.30f;
                        bool all=true;
                        foreach(var axis in new[]{wp.WaypointTransform.right,wp.WaypointTransform.forward,
                            -wp.WaypointTransform.right,-wp.WaypointTransform.forward})
                            all &= new RelativePosition(feet+radius*axis).WaypointId==index;
                        if (!all) break;
                        margin+=1f;
                    }
                    margin+=Mathf.Min(bounds.Extents.x,bounds.Extents.z)*0.01f;
                    if (margin<=bestMargin) continue;
                    h=bh; a=ba; found=true; selectedCabin=index; bestMargin=margin;
                }
                Need(found,"no genuine nonidentity native cabin with a traversable floor");
                humanRole.FpcModule.ServerOverridePosition(h);
                humanRole.FpcModule.Motor.ReceivedPosition=new RelativePosition(h);
                // Advance only the genuine corpse counter with an unrelated dummy. This
                // distinguishes the live corpse serial from the terminal newcomer field.
                prior=DummyUtils.SpawnDummy("Oracle prior separate life");
                Need(prior != null,"prior fixture dummy missing");
                prior!.roleManager.ServerSetRole(RoleTypeId.ClassD,RoleChangeReason.RemoteAdmin);
                for(int i=0;i<5;i++) yield return Timing.WaitForOneFrame;
                prior.playerStats.KillPlayer(new UniversalDamageHandler(-1f,DeathTranslations.Falldown));
                for(int i=0;i<3;i++) yield return Timing.WaitForOneFrame;
                Need(priorBody.HasValue,"separate native corpse event was not observed");
            }
            scp.FpcModule.ServerOverridePosition(a);
            scp.FpcModule.Motor.ReceivedPosition = new RelativePosition(a);
            scp.SubroutineModule.GetSubroutine<Scp953DisguiseController>().ApplyDisguise(Scp953DisguiseRegistry.RevealForm);
            float until = Time.realtimeSinceStartup + 10f;
            while (!scp.FullyRevealed && Time.realtimeSinceStartup < until) yield return Timing.WaitForOneFrame;
            Need(scp.FullyRevealed, "SCP did not reach native reveal");
            if (rotated)
            {
                // Both actors teleported from unrelated spawn locations. Let the native
                // motor, animation and hand attachment settle before the ordinary capture.
                until=Time.realtimeSinceStartup+1.5f;
                while (Time.realtimeSinceStartup<until) yield return Timing.WaitForOneFrame;
                Need(new RelativePosition(scp.FpcModule.Position).WaypointId==selectedCabin &&
                    new RelativePosition(humanRole.FpcModule.Position).WaypointId==selectedCabin,
                    "actors did not settle on selected real cabin floor");
            }
            var pounce = scp.SubroutineModule.GetSubroutine<Scp953PounceAbility>();
            var handler = scp.SubroutineModule.GetSubroutine<Scp953GrappleHandler>();
            // The local dummy has no external input pump; give its own native handler one
            // charging tick before per-frame dummy input would release the key. The game,
            // not the fixture, allocates the simulator serial in this method.
            pounce.IsKeyHeld = true;
            pounce.State = Scp953PounceState.Charging;
            typeof(Scp953GrappleHandler).GetMethod("Update", BindingFlags.Instance | BindingFlags.NonPublic)!
                .Invoke(handler, null);
            var j = new OraclePlugin.JsonWriter();
            j.BeginObject().Key("format").String("sloracle-scp953-terminal-v1")
                .Key("game_version").String(GameCore.Version.VersionString).Key("unity_version").String(Application.unityVersion)
                .Key("seed").Number(seed).Key("unmodified_freeze_seconds").Number(RagdollManager.FreezeTime)
                .Key("fixed_delta_seconds").Float(Time.fixedDeltaTime).Key("entrypoint").String("native ServerInitializeGrapple, not hit validation")
                .Key("layout").String(rotated?"rotated-elevator":"class-d-spawn")
                .Key("chosen_native_cabin").Number(selectedCabin)
                .Key("unrelated_prior_corpse").Number(priorBody.HasValue?(long)priorBody.Value:-1)
                .Key("attacker_before"); V(j,scp.FpcModule.Position); j.Key("victim_before"); V(j,humanRole.FpcModule.Position);
            j.Key("attacker_yaw_degrees").Float(scp.FpcModule.MouseLook.CurrentHorizontal);
            var id = attacker.netId;
            if (Environment.GetEnvironmentVariable("SLORACLE_SCP953_RIG_FIXED") == "1")
            {
                var logger = new GameObject("SLOracle read-only fixed tick capture");
                tickProbe = logger.AddComponent<Scp953RigFixedProbe>();
                tickProbe.Begin(output, attacker.netId, victim.netId);
            }
            handler.ServerInitializeGrapple(victim);
            yield return Timing.WaitForOneFrame;
            Need(Scp953GrapplePhysicsSimulator.TryGetDraggedInstance(attacker, out var sim) &&
                sim.VictimsFate == Scp953GrapplePhysicsSimulator.Fate.DraggedAlive, "native capture not active");
            j.Key("rigidbodies").Number(sim.AllRigidbodies.Length).Key("tracked_transforms").Number(sim.TrackedTransforms.Length)
                .Key("samples").BeginArray();
            Sample(j,"captured",sim,output);
            until = Time.realtimeSinceStartup + 0.45f;
            while (Time.realtimeSinceStartup < until) yield return Timing.WaitForOneFrame;
            attacker.roleManager.ServerSetRole(RoleTypeId.Spectator, RoleChangeReason.RemoteAdmin);
            until = Time.realtimeSinceStartup + 4f;
            while (sim.VictimsFate != Scp953GrapplePhysicsSimulator.Fate.Abandoned && Time.realtimeSinceStartup < until)
                yield return Timing.WaitForOneFrame;
            Need(sim.VictimsFate == Scp953GrapplePhysicsSimulator.Fate.Abandoned && realCorpse.HasValue &&
                realCorpse.Value == sim.VictimRagdollSerial, "original fate/actual-victim callback not observed");
            Sample(j,"abandoned",sim,output);
            NetworkServer.Destroy(attacker.gameObject);
            until = Time.realtimeSinceStartup + 4f;
            while (ReferenceHub.TryGetHubNetID(id,out _) && Time.realtimeSinceStartup < until) yield return Timing.WaitForOneFrame;
            Need(!ReferenceHub.TryGetHubNetID(id,out _),"former attacker still connected");
            Sample(j,"attacker_left",sim,output);
            // Stock headless 15.0 normally leaves the physics enabled indefinitely.
            // Sample that behavior BEFORE changing any setting. Then enable only the
            // stock option's process-local default and let the normal settings reader
            // determine its own freeze interval. No PlayerPrefs write, pose assignment
            // or forced DestroyPhysics is allowed in either branch.
            until = Time.realtimeSinceStartup + 1.0f;
            while (Time.realtimeSinceStartup < until) yield return Timing.WaitForOneFrame;
            Sample(j,"attacker_left_stock_after_one_second",sim,output);
            int stockSeconds = RagdollManager.FreezeTime;
            if (stockSeconds == int.MaxValue)
            {
                UserSetting<bool>.SetDefaultValue(PerformanceVideoSetting.RagdollFreeze,true);
                typeof(RagdollManager).GetMethod("UpdateCleanupPrefs",BindingFlags.Static | BindingFlags.NonPublic)!
                    .Invoke(null, null);
            }
            Need(RagdollManager.FreezeTime >= 0 && RagdollManager.FreezeTime <= 90,
                "native freeze preference unavailable in the isolated process: " + RagdollManager.FreezeTime);
            until = Time.realtimeSinceStartup + RagdollManager.FreezeTime + 12f;
            while (!sim.PhysicsDestroyed && Time.realtimeSinceStartup < until) yield return Timing.WaitForOneFrame;
            Need(sim.PhysicsDestroyed, "native simulator failed to freeze");
            if (rotated)
            {
                Sample(new OraclePlugin.JsonWriter(),"frozen_candidate_diagnostic",sim,output);
                var rp = new RelativePosition(sim.transform.position);
                Need(Quaternion.Angle(sim.transform.rotation,WaypointBase.GetRelativeRotation(rp.WaypointId,sim.transform.rotation))>25f,
                    "simulator did not finish in a nonidentity waypoint");
                Need(priorBody != realCorpse && sim.SyncSerial != realCorpse,
                    "fixture failed to distinguish unrelated corpse, linked corpse and snapshot serial");
            }
            Sample(j,"frozen",sim,output); j.EndArray().Key("freeze_seconds_in_frozen_branch").Number(RagdollManager.FreezeTime)
                .Key("enabled_freeze_via_process_local_stock_preference").Bool(stockSeconds == int.MaxValue)
                .Key("actual_ragdoll_callback_serial").Number((long)realCorpse!.Value);
            watchNewcomer = true;
            File.WriteAllText(Path.Combine(output,"grapple-ready-marker.txt"),"frozen; an ordinary new observer may now join loopback");
            until = Time.realtimeSinceStartup + 18f;
            while (actualSend == null && Time.realtimeSinceStartup < until) yield return Timing.WaitForOneFrame;
            j.Key("observer_send_count").Number(actualSendCount).Key("observer_send_payload_hex").String(actualSend)
                .Key("observer_evidence").String(actualSend == null ? "serializer only; no non-dummy observer send observed" : "native Mirror OutMessageEvent after freeze")
                .EndObject();
            File.WriteAllText(Path.Combine(output,"scp953_terminal.json"),j.ToString());
        }
        finally
        {
            if (tickProbe != null) { tickProbe.Finish(); UnityEngine.Object.Destroy(tickProbe.gameObject); }
            NetworkDiagnostics.OutMessageEvent -= ObserveSend;
            RagdollManager.ServerOnRagdollCreated -= ObserveRagdoll;
            if (prior != null) NetworkServer.Destroy(prior.gameObject);
            if (victim != null) NetworkServer.Destroy(victim.gameObject);
            if (attacker != null) NetworkServer.Destroy(attacker.gameObject);
        }
    }
}
#endif
