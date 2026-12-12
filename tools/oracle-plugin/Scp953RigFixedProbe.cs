#if SLORACLE_15
using System;
using System.IO;
using PlayerRoles.FirstPersonControl.Thirdperson;
using PlayerRoles.PlayableScps.Scp953;
using PlayerRoles.PlayableScps.Scp953.Animations;
using UnityEngine;

namespace SLOracle;

/// Opt-in passive logger. Unity invokes all FixedUpdates before physics integration;
/// next pre-solve sample includes the preceding solve. This component never assigns
/// transforms, velocities, forces, preferences or networking state.
[DefaultExecutionOrder(32000)]
public sealed class Scp953RigFixedProbe : MonoBehaviour
{
    private StreamWriter? _stream;
    private uint _attackerId, _victimId;
    private Scp953GrapplePhysicsSimulator? _sim;
    private int _tick;
    internal void Begin(string output, uint attackerId, uint victimId)
    {
        _attackerId=attackerId; _victimId=victimId;
        _stream=new StreamWriter(Path.Combine(output,"scp953_rig_pre_solve_v2.jsonl"),false,
                                 new System.Text.UTF8Encoding(false));
    }
    private static void V(OraclePlugin.JsonWriter j, Vector3 v) =>
        j.BeginArray().Float(v.x).Float(v.y).Float(v.z).EndArray();
    private static void Q(OraclePlugin.JsonWriter j, Quaternion q) =>
        j.BeginArray().Float(q.x).Float(q.y).Float(q.z).Float(q.w).EndArray();

    private void FixedUpdate()
    {
        if(_stream == null) return;
        try
        {
            if (_sim == null)
            {
                foreach (var s in Scp953GrapplePhysicsSimulator.Instances)
                {
                    if (s.AttackerNetId != _attackerId || s.VictimAliveNetId != _victimId) continue;
                    if (_sim != null) throw new InvalidOperationException("ambiguous simulator for fixture pair");
                    _sim = s;
                }
            }
            if (_sim == null || _sim.PhysicsDestroyed || _tick>=180) return;
            var sim=_sim;
            var j=new OraclePlugin.JsonWriter();
            j.BeginObject().Key("format").String("scp953-fixed-v2")
              .Key("when").String("end of script FixedUpdate; before built-in solver")
              .Key("tick").Number(_tick).Key("frame").Number(Time.frameCount)
              .Key("fixed_time").Float(Time.fixedTime).Key("dt").Float(Time.fixedDeltaTime)
              .Key("fate").String(sim.VictimsFate.ToString())
              .Key("sim").Number(sim.SyncSerial).Key("corpse").Number(sim.VictimRagdollSerial)
              .Key("gravity"); V(j,Physics.gravity);
            if(sim.IsDragged && ReferenceHub.TryGetHubNetID(_attackerId, out var owner) &&
               owner.roleManager.CurrentRole is Scp953Role active &&
               active.FpcModule.CharacterModelInstance is Scp953Model model &&
               model.TryGetSubcontroller<PounceAnimation>(out var pounce))
            {
                var a=pounce.RootAttachmentPoint;
                j.Key("attachment_position");V(j,a.position);
                j.Key("attachment_rotation");Q(j,a.rotation);
            }
            j.Key("root_name").String(sim.RootRigidbody.name).Key("bodies").BeginArray();
            foreach(var rb in sim.AllRigidbodies)
            {
                j.BeginObject().Key("name").String(rb.name).Key("position");V(j,rb.position);
                j.Key("rotation");Q(j,rb.rotation);
                j.Key("velocity");V(j,rb.linearVelocity);
                j.Key("angular_velocity");V(j,rb.angularVelocity);
                j.Key("accumulated_force");V(j,rb.GetAccumulatedForce());
                j.Key("accumulated_torque");V(j,rb.GetAccumulatedTorque());
                j.Key("center_of_mass");V(j,rb.centerOfMass);
                j.Key("inertia");V(j,rb.inertiaTensor);
                j.Key("inertia_rotation");Q(j,rb.inertiaTensorRotation);
                j.Key("sleeping").Bool(rb.IsSleeping()).Key("mass").Float(rb.mass)
                 .Key("solver_iterations").Number(rb.solverIterations)
                 .Key("solver_velocity_iterations").Number(rb.solverVelocityIterations).EndObject();
            }
            j.EndArray().EndObject();
            _stream.WriteLine(j.ToString());
            if ((++_tick % 10)==0) _stream.Flush();
        }
        catch(Exception ex)
        {
            _stream?.Dispose(); _stream=null;
            LabApi.Features.Console.Logger.Error("[grapple fixed oracle] " + ex);
        }
    }
    internal void Finish() { _stream?.Dispose(); _stream=null; }
    private void OnDestroy() => Finish();
}
#endif
