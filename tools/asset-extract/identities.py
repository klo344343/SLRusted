"""Networked objects with their NetworkBehaviours, for spawn messages.

For every NetworkIdentity in the Facility scene and in the prefab files, the behaviours in
`GetComponentsInChildren<NetworkBehaviour>(includeInactive: true)` order (depth-first pre-order,
a GameObject's components before its children), each with its sync settings and the serialized
values of its SyncVar fields (names from the schema, across the class hierarchy). Those values
are what a freshly instantiated object holds before server code changes them.
"""

from __future__ import annotations

import json
from pathlib import Path

from mapgen import _mul, _trs

SCRIPT_IDENTITY = "Mirror.NetworkIdentity"
SCRIPT_EFFECTS = "PlayerEffectsController"
SCRIPT_COLLIDER = "Interactables.InteractableCollider"
SCRIPT_ELEVATOR_PANEL = "Interactables.Interobjects.ElevatorPanel"
SCRIPT_EVENT_OPENER = "Interactables.Interobjects.DoorUtils.DoorEventOpenerExtension"
SCRIPT_DECONTAMINATION = "LightContainmentZoneDecontamination.DecontaminationController"


def _jsonable(v):
    if isinstance(v, dict):
        return {k: _jsonable(x) for k, x in v.items()}
    if isinstance(v, (list, tuple)):
        return [_jsonable(x) for x in v]
    if isinstance(v, bytes):
        return list(v)
    if isinstance(v, float) and v != v:
        return None
    return v


class Behaviours:
    def __init__(self, schema_path: Path):
        schema = json.loads(schema_path.read_text(encoding="utf-8"))
        self.by_name = {b["name"]: b for b in schema["behaviours"]}

    def sync_var_names(self, script: str) -> list[str]:
        """SyncVar field names, base class first (dirty bit order)."""
        chain = []
        name = script
        while name in self.by_name:
            chain.append(self.by_name[name])
            name = self.by_name[name]["base"]
        return [v["name"] for b in reversed(chain) for v in b["sync_vars"]]


def _transform(go):
    for comp in go.m_Component:
        reader = comp.component.deref()
        if reader.type.name in ("Transform", "RectTransform"):
            return reader.read()
    return None


def _behaviours(ex, info: Behaviours, root_go) -> list[dict]:
    result = []

    def walk(go, path: str, matrix):
        for comp in go.m_Component:
            reader = comp.component.deref()
            if reader.type.name != "MonoBehaviour":
                continue
            script = ex.script_name(reader)
            if script not in info.by_name:
                continue
            tree = ex.typetree(reader, script)
            entry = {"script": script, "path": path, "enabled": bool(reader.get_raw_data()[12])}
            if tree is None:
                entry["typetree"] = False
            else:
                entry["sync_mode"] = tree.get("syncMode", 0)
                entry["sync_direction"] = tree.get("syncDirection", 0)
                entry["sync_interval"] = tree.get("syncInterval", 0.0)
                entry["sync_vars"] = {n: _jsonable(tree.get(n)) for n in info.sync_var_names(script)}
                keys = {
                    "MapGeneration.Distributors.Scp079Generator": (
                        "_requiredPermission", "_deniedCooldownTime", "_doorToggleCooldownTime",
                        "_unlockCooldownTime", "_leverDelay"),
                    "AlphaWarheadActivationPanel": (
                        "_keycardColliderId", "_activatorColliderId", "_deniedCooldownDuration"),
                    "TeslaGate": ("sizeOfTrigger", "distanceToIdle", "windupTime", "cooldownTime", "InactiveTime", "sizeOfKiller"),
                    "Scp914.Scp914Controller": ("KnobChangeCooldown", "TotalSequenceTime", "DoorCloseTime", "ItemUpgradeTime", "DoorOpenTime", "ChamberSize"),
                    "BreakableWindow": ("Health", "_preventScpDamage"),
                    "PlayerRoles.PlayableScps.Scp079.Scp079LostSignalHandler": ("_ghostlightLockoutDuration",),
                    # Seasonal objects (holiday override): the pinata's AI timings and the cake's cycle.
                    "Scp956Pinata": (
                        "_changePositionCooldown", "_huntingTime", "_pinataRadius", "_doorOffset",
                        "_raycastRange", "_raycastHeight", "_minDistance", "_floorHeight",
                        "_targettingThickness", "_targettingRange", "_heightTolerance",
                        "_spawnableZones"),
                    "Scp559Cake": ("_maxSlices", "_spawnedDuration", "_respawnTime", "_cakeRadius"),
                    "Christmas.Scp2536.Scp2536Controller": ("_minDistanceSqr", "_maxDistanceSqr"),
                }.get(script, ())
                entry["settings"] = {key: _jsonable(tree[key]) for key in keys if key in tree}
                if script == "MapGeneration.Spawnables.BreakableGlass":
                    # 15.0 replaced BreakableWindow; Health is an auto-property
                    # serialized under its backing-field name.
                    entry["settings"] = {
                        "Health": _jsonable(tree.get("<Health>k__BackingField", tree.get("Health"))),
                        "_preventScpDamage": _jsonable(tree.get("_preventScpDamage", 0)),
                    }
                if script == "PlayerRoles.Voice.Intercom":
                    entry["settings"] = {key: tree[source] for key, source in (
                        ("range", "_range"), ("wakeup_time", "_wakeupTime"),
                        ("sustain_time", "_sustainTime"), ("clip_cooldown", "_clipCooldown"))}
                if script == "InventorySystem.Items.Firearms.Attachments.WorkstationController":
                    collider = ex.pptr(reader, tree["ActivateCollider"]).deref()
                    entry["settings"]["activate_collider_id"] = ex.typetree(collider, ex.script_name(collider))["ColliderId"]
                if script == "Coffee":
                    from items import _curve
                    entry["settings"]["heal_curve"] = _curve(tree["_healProgress"])
                if script == "AdminToys.Scp079CameraToy":
                    # The toy forwards its Scp079Camera's serialized settings: the label, whether
                    # it is the map's main camera, and the per-axis constraints.
                    settings = {key: _jsonable(tree[key])
                                for key in ("ZoneIcon", "_commandName") if key in tree}
                    ref = tree.get("Camera") or {}
                    camera = ex.pptr(reader, ref).deref() if ref.get("m_PathID") else None
                    camera_tree = ex.typetree(camera, ex.script_name(camera)) if camera else None
                    if camera_tree is not None:
                        for key in ("IsMain", "Label"):
                            if key in camera_tree:
                                settings[key] = _jsonable(camera_tree[key])
                        for axis, name in (("VerticalAxis", "VerticalConstraint"),
                                           ("HorizontalAxis", "HorizontalConstraint"),
                                           ("ZoomAxis", "ZoomConstraint")):
                            constraints = (camera_tree.get(axis) or {}).get("_constraints")
                            if constraints is not None:
                                settings[name] = _jsonable(constraints)
                    entry["settings"] = settings
                if script == "AdminToys.ShootingTarget":
                    # `Damage` reports the distance to `_bullsEye.position`; bullets hit the root
                    # `BoxCollider` (`_colliderCenter`/`_colliderSize` below).
                    from facility import relative_transform
                    entry["settings"] = {key: _jsonable(tree[key]) for key in (
                        "_targetName", "_stepSize", "_bullsEyeRadius") if key in tree}
                    entry["settings"]["_bullsEyePosition"] = relative_transform(
                        ex, reader, tree.get("_bullsEye"), root_go)
                    for comp in root_go.m_Component:
                        collider = comp.component.deref()
                        if collider.type.name != "BoxCollider":
                            continue
                        box = ex.typetree(collider, "BoxCollider")
                        if box is not None:
                            entry["settings"]["_colliderCenter"] = _jsonable(box["m_Center"])
                            entry["settings"]["_colliderSize"] = _jsonable(box["m_Size"])
                        break
                if script == "Scp914.Scp914Controller":
                    from facility import relative_transform
                    for name in ("IntakeChamber", "OutputChamber"):
                        entry["settings"][name] = relative_transform(ex, reader, tree[f"<{name}>k__BackingField"], root_go)
                    entry["settings"]["Doors"] = [
                        ex.pptr(reader, door).deref().read().m_GameObject.read().m_Name
                        for door in tree["Doors"]]
                if script == "AlphaWarheadController":
                    entry["settings"] = {
                        "DefaultScenarioId": tree["DefaultScenarioId"],
                        "DeadmanSwitchScenario": {
                            "time": tree["DeadmanSwitchScenario"]["TimeToDetonate"],
                            "additional": tree["DeadmanSwitchScenario"]["AdditionalTime"],
                        },
                        **{key: [{"time": v["TimeToDetonate"], "additional": v["AdditionalTime"]}
                                 for v in tree[key]] for key in ("StartScenarios", "ResumeScenarios")},
                    }
                if script == "BlastDoor" and not entry.get("blast"):
                    # `BlastDoor` has no DoorVariant: only an Animator whose `IsOpen` bool holds
                    # the leaves apart or slides them shut.
                    from door_anim import blast_door_animation
                    anim = blast_door_animation(ex, reader, go, root_go)
                    if anim is not None:
                        entry["blast"] = anim
                policy = tree.get("RequiredPermissions")
                if isinstance(policy, dict) and "RequiredPermissions" in policy:
                    from door_anim import door_animation
                    anim = door_animation(ex, reader, tree, root_go)
                    entry["door"] = {
                        "max_health": tree.get("_maxHealth"),
                        "ignored_damage_sources": tree.get("_ignoredDamageSources", 0),
                        "damageable": bool((tree.get("_brokenPrefab") or {}).get("m_PathID"))
                                      and bool((tree.get("_objectToReplace") or {}).get("m_PathID")),
                        "permissions": policy["RequiredPermissions"],
                        "require_all": bool(policy.get("RequireAll")),
                        "bypass_2176": bool(policy.get("Bypass2176")),
                        "ignore_lockdowns": bool(
                            tree.get("_nonInteractable")
                            or tree.get("_ignoreLockdowns")
                            or tree.get("<IgnoreLockdowns>k__BackingField")
                            or script == "Interactables.Interobjects.ElevatorDoor"
                        ),
                        "cooldown": tree.get("_cooldownDuration", 0.0),
                        "local_position": [row[3] for row in matrix[:3]],
                        # IScp106PassableDoor: BreakableDoor/PryableDoor (and its
                        # Timed173PryableDoor subclass) restrict SCP-106 while locked
                        # (_restrict106WhileLocked); BasicNonInteractableDoor blocks it outright
                        # (_blockScp106). Plain BasicDoor and ElevatorDoor are not passable.
                        "scp106_passable": (
                            not tree.get("_blockScp106", False)
                            if script == "Interactables.Interobjects.BasicNonInteractableDoor"
                            else script in (
                                "Interactables.Interobjects.BreakableDoor",
                                "Interactables.Interobjects.PryableDoor",
                                "Interactables.Interobjects.Timed173PryableDoor",
                            )
                        ),
                        "scp106_restrict_locked": bool(tree.get("_restrict106WhileLocked", False)),
                        # PryableDoor: SCP-096's gate pry checks these serialized fields.
                        "pry_block_mask": tree.get("_blockPryingMask", 0),
                        "pry_anim_duration": tree.get("_pryAnimDuration", 0.0),
                    }
                    if anim is not None:
                        entry["door"]["animation"] = anim
                    sequence = tree.get("<SequenceCtrl>k__BackingField")
                    if isinstance(sequence, dict):
                        # CheckpointDoor: its sequence timings and sub doors (by object name).
                        entry["door"]["open_loop_time"] = sequence.get("<OpenLoopTime>k__BackingField", 0.0)
                        entry["door"]["warning_time"] = sequence.get("<WarningTime>k__BackingField", 0.0)
                        names = []
                        for ref in tree.get("<SubDoors>k__BackingField") or []:
                            if ref and ref.get("m_PathID"):
                                names.append(ex.pptr(reader, ref).deref().read().m_GameObject.read().m_Name)
                        entry["door"]["sub_doors"] = names
                    # DoorVariantExtension.TargetDoor is the door on the same GameObject.
                    entry["door"]["event_opener"] = any(
                        c.component.deref().type.name == "MonoBehaviour"
                        and ex.script_name(c.component.deref()) == SCRIPT_EVENT_OPENER
                        for c in go.m_Component
                    )
                if script == "Interactables.Interobjects.ElevatorDoor":
                    entry["elevator"] = {
                        "group": tree.get("_group", 0),
                        "target_position": [tree["_targetPosition"][k] for k in "xyz"],
                        "top_position": [tree["_topPosition"][k] for k in "xyz"],
                        "bottom_position": [tree["_bottomPosition"][k] for k in "xyz"],
                    }
                if script == "Interactables.Interobjects.AirlockController":
                    entry["airlock"] = {
                        "doors": [ex.pptr(reader, tree[name]).deref().read().m_GameObject.read().m_Name
                                  for name in ("_doorA", "_doorB")],
                        "lockdown_duration": tree["_lockdownDuration"],
                        "lockdown_cooldown": tree["_lockdownCooldown"],
                    }
                if script == SCRIPT_DECONTAMINATION:
                    # DecontaminationPhase: TimeTrigger in minutes (Start scales it by 60).
                    # 15.0 typetrees name the auto-property backing field directly.
                    phases = tree.get("DecontaminationPhases") or tree.get("<DecontaminationPhases>k__BackingField")
                    entry["decontamination"] = [
                        {"time_trigger": p["TimeTrigger"], "function": p["Function"],
                         "announcement": bool(p["AnnouncementLine"]["m_PathID"])}
                        for p in phases or []
                    ]
                if script == SCRIPT_EFFECTS:
                    entry["effects"] = _effects(ex, ex.pptr(reader, tree["effectsGameObject"]).read())
            result.append(entry)
        transform = _transform(go)
        if transform is None:
            return
        for child_ptr in transform.m_Children:
            child = child_ptr.read()
            child_go = child.m_GameObject.read()
            walk(child_go, f"{path}/{child_go.m_Name}", _mul(matrix, _trs(child)))

    transform = _transform(root_go)
    scale = transform.m_LocalScale if transform is not None else None
    sx, sy, sz = (scale.x, scale.y, scale.z) if scale is not None else (1.0, 1.0, 1.0)
    walk(root_go, root_go.m_Name, [[sx, 0, 0, 0], [0, sy, 0, 0], [0, 0, sz, 0], [0, 0, 0, 1]])
    return result


def _effects(ex, root_go) -> list[dict]:
    """MonoBehaviours under `effectsGameObject` in GetComponentsInChildren order, with whether
    their GameObject is active in the hierarchy (the effect lookup skips inactive ones)."""
    result = []

    def walk(go, active: bool):
        active = active and bool(go.m_IsActive)
        for comp in go.m_Component:
            reader = comp.component.deref()
            if reader.type.name == "MonoBehaviour":
                script = ex.script_name(reader)
                entry = {"script": script, "object": go.m_Name, "active": active}
                hypo_prefix = "InventorySystem.Items.Usables.Scp244.Hypothermia."
                tree = ex.typetree(reader, script) if script.startswith(("CustomPlayerEffects.", hypo_prefix)) else None
                if tree is not None and "TimeBetweenTicks" in tree:
                    # TickingEffectBase.TimeBetweenTicks.
                    entry["time_between_ticks"] = tree["TimeBetweenTicks"]
                elif script == "CustomPlayerEffects.Corroding":
                    # `TickingEffectBase.TimeBetweenTicks = 1f` (C# initializer);
                    # the 15.0 typetree for Corroding fails to generate.
                    entry["time_between_ticks"] = 1.0
                elif script == "CustomPlayerEffects.CardiacArrest":
                    # Prefab value 1.0 (14.2.9 extraction); the 15.0 typetree for
                    # CardiacArrest fails to generate (SerializeReference in its
                    # outline hierarchy), so the field cannot be read directly.
                    entry["time_between_ticks"] = 1.0
                if script == "CustomPlayerEffects.SeveredHands" and tree is not None:
                    entry["tick_damage"] = tree["_tickDamage"]
                if script == "CustomPlayerEffects.SeveredEyes" and tree is not None:
                    entry["tick_damage"] = tree["_damagePerTick"]
                if script == "CustomPlayerEffects.Disabled" and tree is not None:
                    entry["parameters"] = {"SpeedMultiplier": tree["SpeedMultiplier"]}
                if tree is not None and script.startswith(hypo_prefix):
                    from items import _curve
                    keys = {
                        "TemperatureSubEffect": ("_maxExitTemp", "_temperatureDrop"),
                        "InstantStatusSubEffect": ("_decaySpeed", "_maxExposure", "_movementSpeedMultiplier",
                                                   "_searchTimeAdditionIncrease", "_searchTimeMultiplierIncrease",
                                                   "_weaponStats"),
                        "HumeShieldSubEffect": ("_hsSustainTime", "_hsDecreaseStartTime", "_hsDecreaseAbsolute",
                                                "_hsDecreasePerExposure"),
                    }.get(script.removeprefix(hypo_prefix), ())
                    if keys:
                        entry["parameters"] = {key: tree[key] for key in keys}
                    if script == hypo_prefix + "DamageSubEffect":
                        entry["parameters"] = {"_damageOverTemperature": _curve(tree["_damageOverTemperature"])}
                if tree is not None and "<StackMultipliers>k__BackingField" in tree:
                    # CokeBase.StackMultipliers: the per-intensity cola stacks. The game's
                    # field names (Scp207Stack.DamageAmount, AntiScp207Stack.HealAmount,
                    # ICokeStack.SpeedMultiplier); the absent amount is 0.
                    entry["cola_stacks"] = [
                        {
                            "speed_multiplier": s["<SpeedMultiplier>k__BackingField"],
                            "damage_amount": s.get("DamageAmount", 0.0),
                            "heal_amount": s.get("HealAmount", 0.0),
                        }
                        for s in tree["<StackMultipliers>k__BackingField"]
                    ]
                result.append(entry)
        transform = _transform(go)
        for child_ptr in transform.m_Children if transform is not None else []:
            walk(child_ptr.read().m_GameObject.read(), active)

    # Awake runs on the prefab instance, whose effects root is activated only in Start.
    walk(root_go, True)
    return result


def _trs(t):
    p, q, sc = t.m_LocalPosition, t.m_LocalRotation, t.m_LocalScale
    x, y, z, w = q.x, q.y, q.z, q.w
    r = [
        [1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w)],
        [2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w)],
        [2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)],
    ]
    scale = (sc.x, sc.y, sc.z)
    m = [[r[i][j] * scale[j] for j in range(3)] + [(p.x, p.y, p.z)[i]] for i in range(3)]
    m.append([0.0, 0.0, 0.0, 1.0])
    return m


def _mul(a, b):
    return [[sum(a[i][k] * b[k][j] for k in range(4)) for j in range(4)] for i in range(4)]


def _qmul(a, b):
    ax, ay, az, aw = a
    bx, by, bz, bw = b
    return [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]


def _rotate(q, v):
    x, y, z, w = q
    vx, vy, vz = v
    tx, ty, tz = 2 * (y * vz - z * vy), 2 * (z * vx - x * vz), 2 * (x * vy - y * vx)
    return [vx + w * tx + (y * tz - z * ty), vy + w * ty + (z * tx - x * tz), vz + w * tz + (x * ty - y * tx)]


def _colliders(ex, root_go) -> list[dict]:
    """InteractableColliders under an identity: id, the interactable they belong to (script and
    path, as in `behaviours`), and the point the server measures distance to
    (`position + TransformDirection(VerificationOffset)`) relative to the identity's own transform
    (its position and rotation not applied, its scale ignored)."""
    result = []

    def walk(go, path: str, matrix, rotation):
        for comp in go.m_Component:
            reader = comp.component.deref()
            if reader.type.name != "MonoBehaviour":
                continue
            script = ex.script_name(reader)
            # InteractableCollider and its subclasses (door buttons are ButtonVariants).
            if script not in (SCRIPT_COLLIDER, SCRIPT_ELEVATOR_PANEL) and not script.startswith("Interactables.Interobjects.DoorButtons."):
                continue
            tree = ex.typetree(reader, script)
            if tree is None or "ColliderId" not in tree:
                continue
            target = None
            # ElevatorPanel.AssignChamber rewrites Target at runtime: the serialized _door,
            # not the authored Target, identifies an external panel's final target.
            ref = tree.get("_door") if script == SCRIPT_ELEVATOR_PANEL else tree.get("Target")
            if ref and ref.get("m_PathID"):
                try:
                    t_reader = ex.pptr(reader, ref).deref()
                    t_go = t_reader.read().m_GameObject.read()
                    target = {"script": ex.script_name(t_reader), "object": t_go.m_Name}
                except Exception:  # noqa: BLE001 - targets outside the file are reported as missing
                    target = None
            off = tree.get("VerificationOffset") or {"x": 0, "y": 0, "z": 0}
            d = _rotate(rotation, [off["x"], off["y"], off["z"]])
            item = {
                "collider_id": tree["ColliderId"],
                "path": path,
                "target": target,
                "point": [matrix[0][3] + d[0], matrix[1][3] + d[1], matrix[2][3] + d[2]],
            }
            if script == SCRIPT_ELEVATOR_PANEL:
                item["elevator_panel"] = {
                    "internal": not (ref and ref.get("m_PathID")),
                    "position": [matrix[0][3], matrix[1][3], matrix[2][3]],
                }
            result.append(item)
        transform = _transform(go)
        for child_ptr in transform.m_Children if transform is not None else []:
            child = child_ptr.read()
            child_go = child.m_GameObject.read()
            q = child.m_LocalRotation
            walk(child_go, f"{path}/{child_go.m_Name}", _mul(matrix, _trs(child)), _qmul(rotation, [q.x, q.y, q.z, q.w]))

    identity_matrix = [[1.0, 0, 0, 0], [0, 1.0, 0, 0], [0, 0, 1.0, 0], [0, 0, 0, 1.0]]
    walk(root_go, root_go.m_Name, identity_matrix, [0.0, 0.0, 0.0, 1.0])
    return result


def _identity(ex, info: Behaviours, obj) -> dict | None:
    tree = ex.typetree(obj, SCRIPT_IDENTITY)
    go = ex.game_object(obj)
    if tree is None or go is None:
        return None
    t = _transform(go)
    s = t.m_LocalScale if t is not None else None
    behaviours = _behaviours(ex, info, go)
    colliders = _colliders(ex, go)
    if t is not None and t.m_Father.m_PathID:
        # Interactables whose colliders sit outside the identity's own subtree: the warhead
        # panel's scanner and start button are siblings of its NetworkIdentity, and SCP-914's
        # knob and start button live under the room's model root while the Scp914Controller
        # identity is a separate child of the room root (their parent in the prefab).
        parent = t.m_Father.read().m_GameObject.read()
        pos, rot = t.m_LocalPosition, t.m_LocalRotation
        for script in ("AlphaWarheadActivationPanel", "Scp914.Scp914Controller"):
            if not any(b["script"] == script for b in behaviours):
                continue
            for collider in _colliders(ex, parent):
                target = collider["target"]
                if target and target["script"] == script and target["object"] == go.m_Name:
                    if any(c["collider_id"] == collider["collider_id"] and c["target"] == target for c in colliders):
                        continue
                    x, y, z = collider["point"]
                    collider["point"] = _rotate([-rot.x, -rot.y, -rot.z, rot.w], [x-pos.x, y-pos.y, z-pos.z])
                    colliders.append(collider)
    return {
        "scene_id": f"{tree['sceneId']:016X}",
        "asset_id": tree["_assetId"],
        "server_only": bool(tree.get("serverOnly")),
        "visible": tree.get("visible", 0),
        "object": go.m_Name,
        "is_root": t is None or t.m_Father.m_PathID == 0,
        "local_scale": [s.x, s.y, s.z] if s is not None else [1.0, 1.0, 1.0],
        "local_position": [t.m_LocalPosition.x, t.m_LocalPosition.y, t.m_LocalPosition.z] if t is not None else [0.0] * 3,
        "local_rotation": [t.m_LocalRotation.x, t.m_LocalRotation.y, t.m_LocalRotation.z, t.m_LocalRotation.w]
        if t is not None else [0.0, 0.0, 0.0, 1.0],
        "behaviours": behaviours,
        "colliders": colliders,
        "net_id_waypoint": any(
            c.component.deref().type.name == "MonoBehaviour"
            and ex.script_name(c.component.deref()) == "RelativePositioning.NetIdWaypoint"
            for c in go.m_Component
        ),
    }


def _path_from_root(go) -> tuple[str, str]:
    """(root object name, path from the root, root name included), like the map generator's."""
    names = [go.m_Name]
    t = _transform(go)
    while t is not None and t.m_Father.m_PathID != 0:
        go = t.m_Father.read().m_GameObject.read()
        names.append(go.m_Name)
        t = _transform(go)
    return names[-1], "/".join(reversed(names))


def extract_identities(ex, scene_file: str, prefab_files: list[str], schema_path: Path) -> dict:
    info = Behaviours(schema_path)

    scene = []
    for _, obj, _ in ex.monobehaviours(ex.load(scene_file), {SCRIPT_IDENTITY}):
        entry = _identity(ex, info, obj)
        if entry is not None:
            scene.append(entry)
    scene.sort(key=lambda x: x["scene_id"])

    # A prefab's own root wins over copies nested in other prefabs (rooms).
    # Identities inside other prefabs (rooms): their own copy, by root prefab and path.
    prefabs: dict[int, dict] = {}
    nested: dict[tuple[str, str, str], dict] = {}
    for sf, obj, _ in ex.monobehaviours(ex.load(*prefab_files), {SCRIPT_IDENTITY}):
        entry = _identity(ex, info, obj)
        if entry is None:
            continue
        if not entry["is_root"]:
            root, path = _path_from_root(ex.game_object(obj))
            source_key = f"{obj.assets_file.name}:{obj.path_id}"
            nested.setdefault((root, path, source_key), {**entry, "root": root, "path": path,
                                                        "source_key": source_key, "file": sf.name})
        if not entry["asset_id"]:
            continue
        entry["file"] = sf.name
        current = prefabs.get(entry["asset_id"])
        if current is None or (entry["is_root"] and not current["is_root"]):
            prefabs[entry["asset_id"]] = entry
    return {
        "scene": scene,
        "prefabs": sorted(prefabs.values(), key=lambda x: x["asset_id"]),
        "nested": [nested[k] for k in sorted(nested)],
    }
