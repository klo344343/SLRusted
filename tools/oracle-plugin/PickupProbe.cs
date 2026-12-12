using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Linq;
using System.Reflection;
using Interactables.Interobjects;
using Interactables.Interobjects.DoorUtils;
using InventorySystem;
using InventorySystem.Items;
using InventorySystem.Items.Firearms.Attachments;
using InventorySystem.Items.Pickups;
using InventorySystem.Items.ThrowableProjectiles;
using MEC;
using Mirror;
using NetworkManagerUtils.Dummies;
using PlayerRoles;
using PlayerRoles.FirstPersonControl;
using RelativePositioning;
using UnityEngine;
using UnityEngine.SceneManagement;
using Logger = LabApi.Features.Console.Logger;
using Object = UnityEngine.Object;

namespace SLOracle;

/// Measures the native pickup prefabs as passive rigid bodies. No item is spawned on the
/// network and no inventory, projectile, fuse, or damage script runs during the experiment.
internal static class PickupProbe
{
    private static readonly ItemType[] Items = {
        ItemType.KeycardJanitor, ItemType.GunCOM15, ItemType.Medkit,
        ItemType.GrenadeHE, ItemType.GrenadeFlash, ItemType.SCP018,
    };

    internal static IEnumerator<float> Record(string output, Action? shutdown)
    {
        var cleanup = new List<GameObject>();
        var scene = SceneManager.CreateScene("SLOracle.Pickups", new CreateSceneParameters(LocalPhysicsMode.Physics3D));
        var physics = scene.GetPhysicsScene();
        float dt = Time.fixedDeltaTime;
        try
        {
            var json = new OraclePlugin.JsonWriter();
            json.BeginObject();
            json.Key("format").String("sloracle-passive-pickups-v1");
            json.Key("game_version").String(GameCore.Version.VersionString);
            json.Key("fixed_step").Float(dt);
            json.Key("cases").BeginArray();
            foreach (var item in Items)
            {
                if (!InventoryItemLoader.AvailableItems.TryGetValue(item, out var template)
                    || template.PickupDropModel == null)
                    throw new InvalidOperationException($"Missing pickup prototype for {item}");
                var pickup = template.PickupDropModel;
                foreach (bool throwInput in new[] { false, true })
                {
                    var floor = new GameObject("Oracle pickup floor");
                    cleanup.Add(floor);
                    SceneManager.MoveGameObjectToScene(floor, scene);
                    floor.transform.position = Vector3.down * 0.5f;
                    floor.AddComponent<BoxCollider>().size = new Vector3(12f, 1f, 12f);

                    // Set up the clone under an inactive parent. Remove authored scripts
                    // before enabling physics, and leave the prefab colliders/materials intact.
                    var fixture = new GameObject("Oracle pickup fixture");
                    cleanup.Add(fixture);
                    fixture.SetActive(false);
                    SceneManager.MoveGameObjectToScene(fixture, scene);
                    var clone = Object.Instantiate(pickup.gameObject, fixture.transform);
                    foreach (var script in clone.GetComponentsInChildren<MonoBehaviour>(true))
                        if (script != null) Object.DestroyImmediate(script);
                    var body = clone.GetComponent<Rigidbody>() ?? throw new InvalidOperationException($"Missing Rigidbody for {item}");
                    fixture.SetActive(true);
                    body.position = Vector3.up * 1.5f;
                    body.rotation = pickup.transform.rotation;
                    body.isKinematic = false;
                    body.linearVelocity = throwInput ? new Vector3(2f, 0f, 0f) : Vector3.zero;
                    body.angularVelocity = throwInput ? new Vector3(0f, 2f, 1f) : Vector3.zero;
                    body.WakeUp();
                    Physics.SyncTransforms();

                    json.BeginObject();
                    json.Key("item").String(item.ToString());
                    json.Key("asset_id").Number((ulong)pickup.netIdentity.assetId);
                    json.Key("input").String(throwInput ? "velocity_and_spin" : "drop");
                    json.Key("mass").Float(body.mass);
                    json.Key("center_of_mass"); Vector(json, body.centerOfMass);
                    json.Key("inertia_tensor"); Vector(json, body.inertiaTensor);
                    json.Key("inertia_tensor_rotation"); Rotation(json, body.inertiaTensorRotation);
                    json.Key("linear_damping").Float(body.linearDamping);
                    json.Key("angular_damping").Float(body.angularDamping);
                    json.Key("gravity").Bool(body.useGravity);
                    json.Key("collision_detection").String(body.collisionDetectionMode.ToString());
                    json.Key("samples").BeginArray();
                    for (int tick = 0; tick <= 100; tick++)
                    {
                        if (tick != 0) physics.Simulate(dt);
                        json.BeginObject();
                        json.Key("tick").Number((long)tick);
                        json.Key("position"); Vector(json, body.position);
                        json.Key("rotation"); Rotation(json, body.rotation);
                        json.Key("velocity"); Vector(json, body.linearVelocity);
                        json.Key("angular_velocity"); Vector(json, body.angularVelocity);
                        json.Key("sleeping").Bool(body.IsSleeping());
                        json.EndObject();
                    }
                    json.EndArray().EndObject();
                    Object.DestroyImmediate(fixture);
                    Object.DestroyImmediate(floor);
                    yield return Timing.WaitForOneFrame;
                }
            }
            json.EndArray().EndObject();
            File.WriteAllText(Path.Combine(output, "passive-pickups-v1.json"), json.ToString());
            Logger.Info("SLOracle: recorded passive native pickups");
        }
        finally
        {
            foreach (var item in cleanup) if (item != null) Object.DestroyImmediate(item);
            SceneManager.UnloadSceneAsync(scene);
            shutdown?.Invoke();
        }
    }

    private static void Vector(OraclePlugin.JsonWriter json, Vector3 v) =>
        json.BeginArray().Float(v.x).Float(v.y).Float(v.z).EndArray();

    private static void Rotation(OraclePlugin.JsonWriter json, Quaternion q) =>
        json.BeginArray().Float(q.x).Float(q.y).Float(q.z).Float(q.w).EndArray();

    /// Samples native inventory drops and throws with their network and activation scripts running.
    internal static IEnumerator<float> RecordGameplay(string output, int seed, Action? shutdown)
    {
        var clock = typeof(PickupStandardPhysics).GetField("_serverOrderClock", BindingFlags.Instance | BindingFlags.NonPublic)!;
        var deadline = typeof(PickupStandardPhysics).GetField("_serverNextUpdateTime", BindingFlags.Instance | BindingFlags.NonPublic)!;
        var ready = typeof(ThrowableItem).GetProperty("ReadyToThrow", BindingFlags.Instance | BindingFlags.NonPublic)!;
        var previousBounce = typeof(Scp018Physics).GetField("_prevBounce", BindingFlags.Instance | BindingFlags.NonPublic)!;
        var nextBounce = typeof(Scp018Physics).GetField("_nextBounce", BindingFlags.Instance | BindingFlags.NonPublic)!;
        var predictionVelocity = typeof(Scp018Physics).GetField("_lastVelocity", BindingFlags.Instance | BindingFlags.NonPublic)!;
        var predictionPosition = typeof(Scp018Physics).GetField("_lastPosition", BindingFlags.Instance | BindingFlags.NonPublic)!;
        var predictionTime = typeof(Scp018Physics).GetField("_lastTime", BindingFlags.Instance | BindingFlags.NonPublic)!;
        var predictionRadius = typeof(Scp018Physics).GetField("_radius", BindingFlags.Instance | BindingFlags.NonPublic)!;
        ReferenceHub? dummy = null;
        ItemPickupBase? pickup = null;
        CollisionDetectionPickup? observedBall = null;
        Action<Collision>? recordContact = null;
        Physics.ContactEventDelegate? recordDropContact = null;
        try
        {
            dummy = DummyUtils.SpawnDummy("Oracle Pickups") ?? throw new InvalidOperationException("Could not spawn pickup dummy.");
            dummy.roleManager.ServerSetRole(RoleTypeId.ClassD, RoleChangeReason.RemoteAdmin);
            for (int i = 0; i < 12; i++) yield return Timing.WaitForOneFrame;
            if (dummy.roleManager.CurrentRole is not IFpcRole initialRole)
                throw new InvalidOperationException("Pickup dummy requires a native FPC role.");
            var spawn = initialRole.FpcModule.Motor.Position;
            var json = new OraclePlugin.JsonWriter();
            json.BeginObject();
            json.Key("format").String("sloracle-gameplay-pickups-v1");
            json.Key("game_version").String(GameCore.Version.VersionString);
            json.Key("unity_version").String(Application.unityVersion);
            json.Key("fixed_step").Float(Time.fixedDeltaTime);
            json.Key("seed").Number((long)seed);
            json.Key("cases").BeginArray();
            foreach (ItemType type in Items.Concat(new[] { ItemType.SCP2176 }))
            {
                // A previous projectile can kill the dummy near the launch point. Respawn at
                // the same location so every trial starts with a valid player and waypoint.
                if (dummy.roleManager.CurrentRole is not IFpcRole)
                {
                    dummy.roleManager.ServerSetRole(RoleTypeId.ClassD, RoleChangeReason.RemoteAdmin);
                    ((IFpcRole)dummy.roleManager.CurrentRole).FpcModule.ServerOverridePosition(spawn);
                    for (int i = 0; i < 12; i++) yield return Timing.WaitForOneFrame;
                }
                var granted = dummy.inventory.ServerAddItem(type, ItemAddReason.AdminCommand);
                if (granted == null) throw new InvalidOperationException($"Could not grant {type}.");
                bool thrown = granted is ThrowableItem;
                if (granted is ThrowableItem throwable)
                {
                    throwable.ServerProcessInitiation();
                    double timeout = NetworkTime.time + 3.0;
                    while (!(bool)ready.GetValue(throwable) && NetworkTime.time < timeout)
                        yield return Timing.WaitForOneFrame;
                    var camera = dummy.PlayerCameraReference;
                    throwable.ServerProcessThrowConfirmation(true, camera.position, camera.rotation, Vector3.zero);
                    // Spawn has registered the identity immediately. OnPickupAdded runs later in
                    // Start, after the initial motion state would already be lost to this probe.
                    pickup = NetworkServer.spawned.Values
                        .Select(identity => identity.GetComponent<ThrownProjectile>())
                        .FirstOrDefault(candidate => candidate != null && candidate.Info.Serial == granted.ItemSerial);
                }
                else
                {
                    pickup = dummy.inventory.ServerDropItem(granted.ItemSerial);
                }
                if (pickup == null) throw new InvalidOperationException($"Native inventory did not spawn a pickup for {type}.");
                var body = pickup.GetComponent<Rigidbody>();
                var physicalContacts = new List<string>();
                if (pickup is Scp018Projectile ball)
                {
                    // CollisionDetectionPickup.OnCollided runs before Scp018Projectile replaces
                    // the standard module. FixedUpdate samples can miss this rigidbody state.
                    observedBall = ball;
                    recordContact = collision => physicalContacts.Add(WritePhysicalContact(body, collision));
                    observedBall.OnCollided += recordContact;
                }
                if (!thrown)
                {
                    int bodyId = body.GetInstanceID();
                    recordDropContact = (_, headers) =>
                    {
                        foreach (var header in headers)
                        {
                            if (header.bodyInstanceID != bodyId && header.otherBodyInstanceID != bodyId)
                                continue;
                            bool first = header.bodyInstanceID == bodyId;
                            for (int i = 0; i < header.pairCount; i++)
                            {
                                ref readonly var pair = ref header.GetContactPair(i);
                                if (pair.contactCount > 0)
                                    physicalContacts.Add(WriteDropContact(pair, first));
                            }
                        }
                    };
                    Physics.ContactEvent += recordDropContact;
                }
                var started = NetworkTime.time;
                json.BeginObject();
                json.Key("item").String(type.ToString());
                json.Key("input").String(thrown ? "throw_full_force" : "inventory_drop");
                json.Key("asset_id").Number((ulong)pickup.netIdentity.assetId);
                json.Key("item_type").Number((long)type);
                json.Key("spawn_physics_base64").String(Convert.ToBase64String(pickup.PhysicsModuleSyncData.ToArray()));
                json.Key("locked_at_spawn").Bool(pickup.Info.Locked);
                json.Key("root_layer").Number((long)pickup.gameObject.layer);
                json.Key("collision_detection").String(body.collisionDetectionMode.ToString());
                json.Key("max_angular_speed").Float(body.maxAngularVelocity);
                if (AttachmentCodeSync.TryGet(pickup.Info.Serial, out uint code))
                    json.Key("attachment_code").Number((ulong)code);
                json.Key("source_position"); Vector(json, dummy.PlayerCameraReference.position);
                json.Key("source_rotation"); Rotation(json, dummy.PlayerCameraReference.rotation);
                json.Key("breakable_doors").BeginArray();
                foreach (var door in DoorVariant.AllDoors.OfType<BreakableDoor>().OrderBy(door => door.netId))
                {
                    json.BeginObject();
                    json.Key("position"); Vector(json, door.transform.position);
                    json.Key("open").Bool(door.TargetState);
                    json.Key("destroyed").Bool(door.IsDestroyed);
                    json.EndObject();
                }
                json.EndArray();
                json.Key("samples").BeginArray();
                bool recordedPredictionStart = false;
                while (pickup != null && NetworkTime.time - started < 6.0)
                {
                    json.BeginObject();
                    json.Key("network_time").Raw(NetworkTime.time.ToString("R", CultureInfo.InvariantCulture));
                    json.Key("fixed_time").Raw(Time.fixedTimeAsDouble.ToString("R", CultureInfo.InvariantCulture));
                    json.Key("position"); Vector(json, body.position);
                    json.Key("rotation"); Rotation(json, body.rotation);
                    json.Key("velocity"); Vector(json, body.linearVelocity);
                    json.Key("angular_velocity"); Vector(json, body.angularVelocity);
                    json.Key("sleeping").Bool(body.IsSleeping());
                    json.Key("mass").Float(body.mass);
                    if (!thrown)
                    {
                        json.Key("center_of_mass"); Vector(json, body.centerOfMass);
                        json.Key("inertia_tensor"); Vector(json, body.inertiaTensor);
                        json.Key("inertia_tensor_rotation"); Rotation(json, body.inertiaTensorRotation);
                    }
                    var colliders = pickup.GetComponentsInChildren<Collider>();
                    json.Key("colliders").Number((long)colliders.Length);
                    json.Key("active_solid_colliders").Number((long)colliders.Count(c => c.enabled && !c.isTrigger));
                    if (pickup is TimeGrenade grenade)
                        json.Key("target_time").Raw(grenade.TargetTime.ToString("R", CultureInfo.InvariantCulture));
                    json.Key("physics_module").String(pickup.PhysicsModule?.GetType().Name ?? "");
                    if (pickup.PhysicsModule is PickupStandardPhysics module)
                    {
                        json.Key("next_sequence").Number((long)(byte)clock.GetValue(module));
                        json.Key("next_update").Raw(((double)deadline.GetValue(module)).ToString("R", CultureInfo.InvariantCulture));
                    }
                    if (!recordedPredictionStart && pickup.PhysicsModule is Scp018Physics prediction)
                    {
                        recordedPredictionStart = true;
                        WriteBounce(json, "previous_bounce", previousBounce.GetValue(prediction)!);
                        WriteBounce(json, "next_bounce", nextBounce.GetValue(prediction)!);
                    }
                    if (pickup.PhysicsModule is Scp018Physics currentPrediction)
                    {
                        WriteBounce(json, "interval_start", previousBounce.GetValue(currentPrediction)!);
                        WriteBounce(json, "interval_end", nextBounce.GetValue(currentPrediction)!);
                        var tail = (RelativePosition)predictionPosition.GetValue(currentPrediction)!;
                        var velocity = (Vector3)predictionVelocity.GetValue(currentPrediction)!;
                        json.Key("prediction_tail").BeginObject();
                        json.Key("network_time").Raw(((double)predictionTime.GetValue(currentPrediction)!).ToString("R", CultureInfo.InvariantCulture));
                        json.Key("position"); Vector(json, tail.Position);
                        json.Key("waypoint").Number((long)tail.WaypointId);
                        json.Key("velocity"); Vector(json, velocity);
                        json.Key("radius").Float((float)predictionRadius.GetValue(currentPrediction)!);
                        json.Key("kinetic_energy").Float(0.5f * body.mass * velocity.sqrMagnitude);
                        json.EndObject();
                    }
                    json.EndObject();
                    yield return Timing.WaitForOneFrame;
                }
                json.EndArray();
                if (observedBall is not null)
                {
                    observedBall.OnCollided -= recordContact;
                    observedBall = null;
                    recordContact = null;
                    json.Key("physical_contacts").BeginArray();
                    foreach (var contact in physicalContacts) json.Raw(contact);
                    json.EndArray();
                }
                if (recordDropContact is not null)
                {
                    Physics.ContactEvent -= recordDropContact;
                    recordDropContact = null;
                    json.Key("rigid_contact_pairs").BeginArray();
                    foreach (var contact in physicalContacts) json.Raw(contact);
                    json.EndArray();
                }
                json.Key("destroyed").Bool(pickup == null);
                json.EndObject();
                if (pickup != null) NetworkServer.Destroy(pickup.gameObject);
                pickup = null;
            }
            json.EndArray().EndObject();
            File.WriteAllText(Path.Combine(output, "gameplay-pickups-v1.json"), json.ToString());
            Logger.Info("SLOracle: recorded native inventory drops and activated throws");
        }
        finally
        {
            if (recordDropContact is not null)
                Physics.ContactEvent -= recordDropContact;
            if (observedBall is not null && recordContact is not null)
                observedBall.OnCollided -= recordContact;
            if (pickup != null) NetworkServer.Destroy(pickup.gameObject);
            if (dummy != null) NetworkServer.Destroy(dummy.gameObject);
            shutdown?.Invoke();
        }
    }

    // Keep Unity's pair ordering: normal and impulse signs refer to that ordering.
    private static string WriteDropContact(in ContactPair pair, bool pickupFirst)
    {
        var json = new OraclePlugin.JsonWriter();
        json.BeginObject();
        json.Key("fixed_time").Raw(Time.fixedTimeAsDouble.ToString("R", CultureInfo.InvariantCulture));
        json.Key("pickup_first").Bool(pickupFirst);
        WriteContactCollider(json, "pickup_collider", pickupFirst ? pair.collider : pair.otherCollider);
        WriteContactCollider(json, "other_collider", pickupFirst ? pair.otherCollider : pair.collider);
        json.Key("impulse_sum"); Vector(json, pair.impulseSum);
        json.Key("contacts").BeginArray();
        for (int i = 0; i < pair.contactCount; i++)
        {
            ref readonly var point = ref pair.GetContactPoint(i);
            json.BeginObject();
            json.Key("position"); Vector(json, point.position);
            json.Key("normal"); Vector(json, point.normal);
            json.Key("impulse"); Vector(json, point.impulse);
            json.Key("separation").Float(point.separation);
            json.EndObject();
        }
        json.EndArray().EndObject();
        return json.ToString();
    }

    private static void WriteContactCollider(OraclePlugin.JsonWriter json, string key, Collider? collider)
    {
        json.Key(key);
        if (collider == null)
        {
            json.Raw("null");
            return;
        }
        json.BeginObject();
        json.Key("name").String(collider.name);
        json.Key("type").String(collider.GetType().Name);
        json.Key("contact_offset").Float(collider.contactOffset);
        if (collider is CapsuleCollider capsule)
        {
            json.Key("center"); Vector(json, capsule.center);
        }
        if (collider.sharedMaterial is PhysicsMaterial material && material != null)
        {
            json.Key("material").String(material.name);
            json.Key("static_friction").Float(material.staticFriction);
            json.Key("dynamic_friction").Float(material.dynamicFriction);
            json.Key("restitution").Float(material.bounciness);
            json.Key("friction_combine").String(material.frictionCombine.ToString());
            json.Key("bounce_combine").String(material.bounceCombine.ToString());
        }
        json.EndObject();
    }

    private static string WritePhysicalContact(Rigidbody body, Collision collision)
    {
        var json = new OraclePlugin.JsonWriter();
        json.BeginObject();
        json.Key("network_time").Raw(NetworkTime.time.ToString("R", CultureInfo.InvariantCulture));
        json.Key("fixed_time").Raw(Time.fixedTimeAsDouble.ToString("R", CultureInfo.InvariantCulture));
        json.Key("position"); Vector(json, body.position);
        json.Key("rotation"); Rotation(json, body.rotation);
        json.Key("linear_velocity"); Vector(json, body.linearVelocity);
        json.Key("angular_velocity"); Vector(json, body.angularVelocity);
        json.Key("relative_velocity"); Vector(json, collision.relativeVelocity);
        json.Key("impulse"); Vector(json, collision.impulse);
        json.Key("contacts").BeginArray();
        for (int i = 0; i < collision.contactCount; i++)
        {
            ContactPoint contact = collision.GetContact(i);
            json.BeginObject();
            json.Key("point"); Vector(json, contact.point);
            json.Key("normal"); Vector(json, contact.normal);
            json.Key("separation").Float(contact.separation);
            json.Key("this_contact_offset").Float(contact.thisCollider.contactOffset);
            json.Key("other_contact_offset").Float(contact.otherCollider.contactOffset);
            json.Key("other_collider").String(contact.otherCollider.name);
            json.EndObject();
        }
        json.EndArray().EndObject();
        return json.ToString();
    }

    private static void WriteBounce(OraclePlugin.JsonWriter json, string key, object sample)
    {
        var type = sample.GetType();
        var time = (double)type.GetField("Time")!.GetValue(sample)!;
        var position = (RelativePosition)type.GetField("RelPos")!.GetValue(sample)!;
        var verticalSpeed = (float)type.GetField("VerticalSpeed")!.GetValue(sample)!;
        json.Key(key).BeginObject();
        json.Key("network_time").Raw(time.ToString("R", CultureInfo.InvariantCulture));
        json.Key("position"); Vector(json, position.Position);
        json.Key("waypoint").Number((long)position.WaypointId);
        json.Key("vertical_speed").Float(verticalSpeed);
        json.EndObject();
    }
}
