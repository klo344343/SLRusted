"""Networked objects with their NetworkBehaviours, for spawn messages.

For every NetworkIdentity in the Facility scene and in the prefab files, the behaviours in
`GetComponentsInChildren<NetworkBehaviour>(includeInactive: true)` order (depth-first pre-order,
a GameObject's components before its children), each with its sync settings and the serialized
values of its SyncVar fields (names from the schema, across the class hierarchy). Those values
are what a freshly instantiated object holds before server code changes them.
"""

from __future__ import annotations

import json
import sys
from pathlib import Path

from mapgen import _mul, _trs

SCRIPT_IDENTITY = "Mirror.NetworkIdentity"
SCRIPT_EFFECTS = "PlayerEffectsController"
SCRIPT_COLLIDER = "Interactables.InteractableCollider"
SCRIPT_ELEVATOR_PANEL = "Interactables.Interobjects.ElevatorPanel"
SCRIPT_EVENT_OPENER = "Interactables.Interobjects.DoorUtils.DoorEventOpenerExtension"
SCRIPT_DOOR_CRUSHER = "Interactables.Interobjects.DoorUtils.DoorCrusherExtension"
SCRIPT_DECONTAMINATION = "LightContainmentZoneDecontamination.DecontaminationController"
ALARM_SYNC = "MapGeneration.Decoration.EnvironmentalAlarmSync"
ALARM_COMPONENT = "MapGeneration.Decoration.EnvironmentalAlarm"
ALARM_TRIGGERS = {
    "MapGeneration.Decoration.ExplosionAlarmTrigger": "explosion_alarm_trigger",
    "MapGeneration.Decoration.DeathAlarmTrigger": "death_alarm_trigger",
}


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


def _ntf_deployment(ex, reader, tree, root_go):
    from facility import relative_transform

    def component(key):
        obj = ex.pptr(reader, tree[key]).deref()
        return obj, ex.typetree(obj, ex.script_name(obj))

    animator, animation = component("_sequenceAnimator")
    dummy_reader, dummy = component("_dummyTemplate")
    arrival = animation["_arrivalAnimation"]
    path = ex.pptr(animator, arrival["<Path>k__BackingField"]).deref()
    waypoints = ex.typetree(path, ex.script_name(path))["<Waypoints>k__BackingField"]
    hover = relative_transform(ex, path, waypoints[-1], root_go)
    helicopter = ex.pptr(animator, animation["_helicopterPrefab"]).read()
    components = (c.component.deref() for c in helicopter.m_Component)
    details = next(c for c in components if c.type.name == "MonoBehaviour"
                   and ex.script_name(c).endswith(".NtfHelicopter.HelicopterDetailsAnims"))
    ropes = ex.typetree(details, ex.script_name(details))["_ropes"]
    from ntf_motion import deployment_motion
    motion = deployment_motion(ex, path, ex.typetree(path, ex.script_name(path)), root_go,
                               arrival, details, ropes, helicopter, dummy_reader, dummy)
    delay = tree["_minMaxDeployDelay"]
    return {
        "motion": motion,
        "waiting": relative_transform(ex, reader, tree["_undeployedSpawnpoint"], root_go)["local_position"],
        "points": [relative_transform(ex, reader, p, root_go)["local_position"] for p in tree["_spawnpoints"]],
        "hover": hover["local_position"], "rotation": hover["local_rotation"],
        "ropes": [relative_transform(ex, details, r, helicopter)["local_position"] for r in ropes],
        "delay": [delay["x"], delay["y"]],
        "durations": [dummy[k]["<ToggleOnDuration>k__BackingField"]
                      for k in ("_jumpOut", "_rappelling", "_restoring")],
        "speed": dummy["_moveSpeed"], "acceleration": dummy["_moveAcceleration"],
        "move_time": dummy["_serverMoveToSpawnTime"],
    }


def _alarm_trigger_settings(ex, go):
    """Only enabled triggers on this identity's own alarm object are authoritative."""
    scripts = []
    for member in go.m_Component:
        component = member.component.deref()
        if component.type.name == "MonoBehaviour" and component.get_raw_data()[12] == 1:
            scripts.append(ex.script_name(component))
    if scripts.count(ALARM_COMPONENT) != 1 or scripts.count(ALARM_SYNC) != 1:
        return {}
    return {marker: True for script, marker in ALARM_TRIGGERS.items()
            if scripts.count(script) == 1}


def _door_crusher_settings(ex, door, go):
    """Project the enabled PB2 crusher's exact same-object trigger and bound door."""
    import math

    members = [c.component.deref() for c in go.m_Component]
    extensions = [
        c for c in members
        if c.type.name == "MonoBehaviour" and c.get_raw_data()[12] == 1
        and ex.script_name(c) == SCRIPT_DOOR_CRUSHER
    ]
    if len(extensions) != 1:
        return None
    extension = extensions[0]
    tree = ex.typetree(extension, SCRIPT_DOOR_CRUSHER)
    if tree is None or not all((tree.get(key) or {}).get("m_PathID") for key in ("TargetDoor", "DeathCollider")):
        return None
    target = ex.pptr(extension, tree["TargetDoor"]).deref()
    collider = ex.pptr(extension, tree["DeathCollider"]).deref()
    same = lambda a, b: a.assets_file is b.assets_file and a.path_id == b.path_id
    if not same(door, target) or collider.type.name != "BoxCollider" or not any(same(collider, c) for c in members):
        return None
    box = collider.read_typetree()
    if not box.get("m_IsTrigger"):
        return None
    center = [box["m_Center"][axis] for axis in "xyz"]
    size = [box["m_Size"][axis] for axis in "xyz"]
    minimum, maximum, damage = (tree[name] for name in (
        "MinCrushThreshold", "MaxCrushThreshold", "ScpCrushDamage"))
    if (not all(math.isfinite(v) for v in [*center, *size, minimum, maximum, damage])
            or not 0 <= minimum < maximum <= 1 or damage < 0 or any(v <= 0 for v in size)):
        return None
    return {"center": center, "size": size, "min": minimum, "max": maximum,
            "damage": damage, "ignore_scps": bool(tree["IgnoreScps"])}


def _open_on_prying(tree, script: str, path: str) -> bool:
    if script == "Interactables.Interobjects.PryableDoor" and "_openOnPrying" not in tree:
        print(
            f"warning: {script} at {path!r} lacks _openOnPrying; retaining false default",
            file=sys.stderr,
        )
    return bool(tree.get("_openOnPrying", False))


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
                    # The stock client owns the clip; the server only needs its two timings.
                    "MapGeneration.Spawnables.AudioLog": ("_clipSkipSeconds", "_audioDuration"),
                    "MapGeneration.Distributors.Scp079Generator": (
                        "_requiredPermission", "_deniedCooldownTime", "_doorToggleCooldownTime",
                        "_unlockCooldownTime", "_leverDelay"),
                    "MapGeneration.Distributors.EmergencyGenerator": (
                        "_requiredPermission", "_deniedCooldownTime", "_doorToggleCooldownTime",
                        "_unlockCooldownTime", "_leverDelay", "_postWarheadActivationTimeSeconds"),
                    "AlphaWarheadNukesitePanel": ("_leverCooldown",),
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
                if script == "EscapeBarrier":
                    bounds = tree["_civilianDetectionRange"]
                    arms = tree["_barriers"]
                    entry["settings"]["escape_barrier"] = {
                        "center": [bounds["m_Center"][axis] for axis in "xyz"],
                        "extents": [bounds["m_Extent"][axis] for axis in "xyz"],
                        "chaos_frames": [
                            [arm["<ChaosCarOpenFrame>k__BackingField"],
                             arm["<ChaosCarCloseFrame>k__BackingField"]]
                            for arm in arms
                        ],
                    }
                if script == "RoomLightController":
                    key = "<PreventBlackouts>k__BackingField"
                    if key in tree:
                        value = tree[key]
                        if type(value) not in (bool, int) or value not in (0, 1):
                            raise ValueError(f"Invalid RoomLightController {key}: {value!r}")
                        entry["settings"][key] = bool(value)
                if script == ALARM_SYNC and path == root_go.m_Name:
                    entry["settings"].update(_alarm_trigger_settings(ex, go))
                if script == "AmbientSoundPlayer":
                    # Preserve stock indices without exporting any audio references.
                    entry["settings"] = {
                        "minTime": tree["minTime"],
                        "maxTime": tree["maxTime"],
                        "ambient_cues": [
                            {"repeatable": bool(clip["repeatable"]), "played": bool(clip["played"])}
                            for clip in tree["clips"]
                        ],
                    }
                if script.endswith(".NtfHelicopter.HelicopterSequenceSpawner"):
                    entry["settings"]["deployment"] = _ntf_deployment(ex, reader, tree, root_go)
                if script.endswith(".NtfHelicopter.HelicopterSequenceAnimator"):
                    # Misc.GetDuration reads the final key of the progress curve.
                    curve = tree["_arrivalAnimation"]["<ProgressCurve>k__BackingField"]
                    entry["settings"] = {
                        "arrival_duration": curve["m_Curve"][-1]["time"],
                        "_serverAutoReturnTime": tree["_serverAutoReturnTime"],
                    }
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
                if script == "PlayerRoles.Voice.LandlinePhones.LandlinePhone":
                    from items import _curve
                    curve = _curve(tree["_transmitterVolumeOverDistance"])
                    if curve is None:
                        raise ValueError("LandlinePhone has no transmitter volume curve")
                    entry["settings"] = {
                        "max_ringing_time_before_busy": tree["_maxRingingTimeBeforeBusy"],
                        "on_disconnect_cooldown": tree["_onDisconnectCooldown"],
                        "audible_range": tree["_audibleRange"],
                        "auto_hangup_without_usage_time": tree["_autoHangupWithoutUsageTime"],
                        "transmitter_volume_over_distance": curve,
                    }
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
                        "open_on_prying": _open_on_prying(tree, script, path),
                        "prevented_roles": [int(v) for v in (tree.get("_preventedRoles") or [])],
                        "pry_positions": len(tree.get("PryPositions") or []),
                    }
                    if anim is not None:
                        entry["door"]["animation"] = anim
                    if path == root_go.m_Name:
                        crusher = _door_crusher_settings(ex, reader, go)
                        if crusher is not None:
                            entry["settings"]["crusher"] = crusher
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
                # PB1 DiagonalCargoElevatorDoor calls ElevatorDoor.Awake and
                # registers the same inherited stop fields (notably for Gate B).
                if script in (
                    "Interactables.Interobjects.ElevatorDoor",
                    "Interactables.Interobjects.DiagonalCargoElevatorDoor",
                ):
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
                    effects_root = ex.pptr(reader, tree["effectsGameObject"]).read()
                    entry["effects"] = (ex.player_effects(effects_root) if hasattr(ex, "player_effects")
                                        else _effects(ex, effects_root))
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
                    if target["script"] == "MapGeneration.Distributors.EmergencyGenerator":
                        target_go_reader = t_go.object_reader
                        root_reader = root_go.object_reader
                        target["same_identity_root"] = (
                            target_go_reader.assets_file is root_reader.assets_file
                            and target_go_reader.path_id == root_reader.path_id
                        )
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


# Explicit local-only content cohort. This does not describe runtime behaviours.
LOCAL_DOORS = {
    "Interactables.Interobjects.BasicDoor",
    "Interactables.Interobjects.BasicNonInteractableDoor",
    "Interactables.Interobjects.BreakableDoor",
    "Interactables.Interobjects.CheckpointDoor",
    "Interactables.Interobjects.DiagonalCargoElevatorDoor",
    "Interactables.Interobjects.ElevatorDoor",
    "Interactables.Interobjects.PryableDoor",
    "Interactables.Interobjects.Timed173PryableDoor",
}
LOCAL_ELEVATORS = {
    "Interactables.Interobjects.DiagonalCargoElevatorDoor",
    "Interactables.Interobjects.ElevatorDoor",
}
LOCAL_NTF = "PlayerRoles.FirstPersonControl.Spawnpoints.SpawnSequences.NtfHelicopter."
LOCAL_SPAWNER = LOCAL_NTF + "HelicopterSequenceSpawner"
LOCAL_ANIMATOR = LOCAL_NTF + "HelicopterSequenceAnimator"
LOCAL_AIRLOCK = "Interactables.Interobjects.AirlockController"
LOCAL_LIGHT = "RoomLightController"
LOCAL_GAMEPLAY = LOCAL_DOORS | {
    "BlastDoor", LOCAL_AIRLOCK, LOCAL_LIGHT, LOCAL_SPAWNER, LOCAL_ANIMATOR,
}


LOCAL_DRIVER_PREFIX = "Interactables.Interobjects.DoorUtils."
LOCAL_CHECKPOINT = "Interactables.Interobjects.CheckpointDoor"


def _local_component_source(reader):
    return f"{reader.assets_file.name}:{reader.path_id}"


def _local_door_motion(ex, reader, script, go, tree, chambers):
    from door_anim import door_animation
    from integrity_report import finite_vector
    import math

    driver_ref = tree.get("_mainDriver") or {}
    animator_ref = tree.get("MainAnimator") or {}
    if script == LOCAL_CHECKPOINT:
        if (driver_ref.get("m_PathID") or animator_ref.get("m_PathID")
                or any(c.component.deref().type.name == "Animator" for c in go.m_Component)):
            return {}, ["composite_driver"]
        children = tree.get("<SubDoors>k__BackingField")
        sequence = tree.get("<SequenceCtrl>k__BackingField")
        if not children or not isinstance(sequence, dict):
            return {}, ["composite_subdoors_or_sequence"]
        timings = ("<OpenLoopTime>k__BackingField", "<WarningTime>k__BackingField")
        if any(type(sequence.get(name)) not in (int, float)
               or not math.isfinite(sequence[name]) or sequence[name] < 0 for name in timings):
            return {}, ["composite_sequence_timing"]
        subdoors = []
        for ref in children:
            if not isinstance(ref, dict) or not ref.get("m_PathID"):
                return {}, ["composite_subdoor_ref"]
            child = ex.pptr(reader, ref).deref()
            child_go = ex.game_object(child)
            if child_go is None:
                return {}, ["composite_subdoor_object"]
            subdoors.append({"component_source": _local_component_source(child),
                             "path": _path_from_root(child_go)[1]})
        return {"animation_source": "composite", "subdoors": subdoors,
                "open_loop_time": sequence[timings[0]], "warning_time": sequence[timings[1]]}, []

    if driver_ref.get("m_PathID"):
        driver = ex.pptr(reader, driver_ref).deref()
        driver_script = ex.script_name(driver)
        source = _local_component_source(driver)
        if driver_script == LOCAL_DRIVER_PREFIX + "DelegatedDoorDriver" and script in LOCAL_ELEVATORS:
            if animator_ref.get("m_PathID"):
                return {}, ["delegated_animator_conflict"]
            group = tree.get("_group")
            chamber = chambers.get(group) if type(group) is int else None
            if chamber is None:
                return {"animation_source": "delegated_elevator", "driver_source": source}, ["elevator_chamber"]
            gate = chamber.get("gate_b_animation")
            mode = "gate_b_animation" if gate else "door_panels"
            panels = chamber.get("door_panels")
            valid_motion = (isinstance(gate, dict) and bool(gate.get("states")) and bool(gate.get("transforms"))
                            if gate else isinstance(panels, list) and bool(panels)
                            and all(isinstance(panel.get("path"), str) and panel["path"]
                                    and finite_vector(panel.get("delta"), 3) for panel in panels))
            asset_id = chamber.get("asset_id")
            if not valid_motion or type(asset_id) is not int or asset_id <= 0:
                return {"animation_source": "delegated_elevator", "driver_source": source}, ["elevator_chamber_motion"]
            return {"animation_source": "delegated_elevator", "driver_source": source,
                    "chamber_asset_id": chamber["asset_id"], "chamber_motion": mode}, []
        if driver_script == LOCAL_DRIVER_PREFIX + "RollerDoorDriver":
            return {"animation_source": "roller", "driver_source": source}, ["roller_motion_solver"]
        if driver_script != LOCAL_DRIVER_PREFIX + "AnimatorDoorDriver":
            return {}, ["animation_driver"]
    elif not animator_ref.get("m_PathID"):
        return {}, ["animation_driver"]
    animation = door_animation(ex, reader, tree, go)
    if animation is None:
        return {}, ["animation"]
    return {"animation_source": "animator", "animation": animation}, []


def _local_settings(ex, reader, script, go, chambers):
    from door_anim import blast_door_animation
    from integrity_report import finite_vector

    tree = ex.typetree(reader, script)
    if tree is None:
        return {}, ["typetree"]
    settings = {}
    missing = []

    def store(name, value):
        if value is None:
            missing.append(name)
        else:
            settings[name] = value

    if script in LOCAL_DOORS:
        motion, gaps = _local_door_motion(ex, reader, script, go, tree, chambers)
        settings.update(motion)
        missing.extend(gaps)
        if script in LOCAL_ELEVATORS:
            for name in ("_group", "_targetPosition", "_topPosition", "_bottomPosition"):
                value = tree.get(name)
                if name == "_group":
                    value = value if type(value) is int else None
                else:
                    value = [value.get(axis) for axis in "xyz"] if isinstance(value, dict) else None
                    if not finite_vector(value, 3):
                        value = None
                store(name, value)
    elif script == "BlastDoor":
        store("animation", blast_door_animation(ex, reader, go, go))
    elif script == LOCAL_LIGHT:
        key = "<PreventBlackouts>k__BackingField"
        value = tree.get(key)
        if value is not None and (type(value) not in (bool, int) or value not in (0, 1)):
            raise ValueError(f"invalid room light flag: {value!r}")
        store(key, None if value is None else bool(value))
    elif script == LOCAL_AIRLOCK:
        for name in ("_lockdownDuration", "_lockdownCooldown"):
            store(name, tree.get(name))
    elif script == LOCAL_SPAWNER:
        store("deployment", _ntf_deployment(ex, reader, tree, go))
    elif script == LOCAL_ANIMATOR:
        curve = tree.get("_arrivalAnimation", {}).get("<ProgressCurve>k__BackingField", {}).get("m_Curve", [])
        store("arrival_duration", curve[-1]["time"] if curve else None)
        store("_serverAutoReturnTime", tree.get("_serverAutoReturnTime"))
    return settings, missing


def _local_sources(mapgen):
    import re
    sources = {}
    for room_key, room in sorted(mapgen["rooms"].items()):
        for entry in room["identities"]:
            source = entry["source_key"]
            if not re.fullmatch(r"sharedassets[0-9]+\.assets:-?[0-9]+", source):
                raise ValueError(f"invalid room-local source key: {source}")
            if source in sources:
                raise ValueError(f"duplicate room-local source: {source}")
            if not entry["path"].startswith(room["prefab"] + "/") and entry["path"] != room["prefab"]:
                raise ValueError(f"room-local path outside owner: {source}")
            sources[source] = (room_key, room["prefab"], entry)
    if not sources:
        raise ValueError("no room-local sources")
    return sources


def _local_composite_gaps(nested):
    known = {}
    for row in nested:
        for component in row["components"]:
            key = (row["room_key"], row["path"], component["component_source"])
            if key in known:
                raise ValueError(f"duplicate local component source: {key}")
            known[key] = component["settings"]
    gaps = []
    for row in nested:
        for component in row["components"]:
            settings = component["settings"]
            if settings.get("animation_source") != "composite":
                continue
            seen = set()
            for child in settings["subdoors"]:
                key = (row["room_key"], child["path"], child["component_source"])
                if key in seen or not known.get(key, {}).get("animation"):
                    gaps.append({"source_key": row["source_key"], "script": component["script"],
                                 "field": "composite_subdoor_animation", "subdoor": child})
                seen.add(key)
    return gaps


LOCAL_SUPPLEMENT = {
    "breakable_glass": ("Breakable.?Glass", "MapGeneration.Spawnables.BreakableGlass"),
    "landline": ("Landline Phone", "PlayerRoles.Voice.LandlinePhones.LandlinePhone"),
    "workstation": ("Work Station", "InventorySystem.Items.Firearms.Attachments.WorkstationController"),
    "audio_log": ("Audio Log", "MapGeneration.Spawnables.AudioLog"),
}


LOCAL_NEXT_SUPPLEMENT = {
    "tesla": ("^Tesla Gate Rework$", "TeslaGate"),
    "scp914": ("^SCP-914 Controller$", "Scp914.Scp914Controller"),
    "scp330": ("^SCP-330$", "Interactables.Interobjects.Scp330Interobject"),
}
LOCAL_ALL_SUPPLEMENT = {**LOCAL_SUPPLEMENT, **LOCAL_NEXT_SUPPLEMENT}
LOCAL_RESIDUAL_SCRIPTS = LOCAL_GAMEPLAY | {script for _, script in LOCAL_ALL_SUPPLEMENT.values()} | {"Snowpile"}


def local_supplement_cohort(previous, expected_digest, accepted=None):
    import hashlib
    import re
    coverage = previous["coverage"]
    excluded = previous["excluded"]
    if (previous.get("complete_runtime") is not False or len(excluded) != coverage["excluded"]
            or coverage["selected"] + coverage["excluded"] != coverage["room_identity_sources"]):
        raise ValueError("invalid prior local projection coverage")
    selected = []
    seen = set()
    covered = set()
    categories = LOCAL_SUPPLEMENT
    if accepted is not None:
        categories = LOCAL_NEXT_SUPPLEMENT
        accepted_coverage = accepted["coverage"]
        if (accepted.get("complete_runtime") is not False
                or accepted_coverage["room_identity_sources"] != coverage["room_identity_sources"]
                or accepted_coverage["selected"] != len(accepted["nested"])
                or accepted_coverage["eligible"] != accepted_coverage["selected"]
                or accepted_coverage["excluded"] or accepted["excluded"]
                or accepted["missing_fields"] or accepted["typetree_failures"]):
            raise ValueError("invalid accepted supplement coverage")
        prior_rows = {row["source_key"]: row for row in excluded}
        for row in accepted["nested"]:
            source = row["source_key"]
            prior = prior_rows.get(source)
            if (source in covered or prior is None
                    or any(prior[key] != row[key] for key in ("room_key", "path"))):
                raise ValueError(f"accepted supplement source/owner mismatch: {source}")
            covered.add(source)
    for row in excluded:
        source = row["source_key"]
        if source in seen:
            raise ValueError(f"duplicate prior excluded source: {source}")
        seen.add(source)
        if source in covered:
            continue
        name = row["path"].rsplit("/", 1)[-1]
        for category, (pattern, _) in categories.items():
            if re.search(pattern, name, re.IGNORECASE):
                selected.append({"category": category, "source_key": source,
                                 "room_key": row["room_key"], "path": row["path"]})
                break
    selected.sort(key=lambda row: row["source_key"])
    digest = hashlib.sha256(json.dumps(selected, sort_keys=True, separators=(",", ":"),
                                       ensure_ascii=True).encode("utf-8")).hexdigest()
    if not selected or digest != expected_digest.lower():
        raise ValueError(f"ordinary supplement cohort digest mismatch: {digest}")
    return selected


def _local_supplement_settings(ex, reader, script, go):
    import math
    from items import _curve
    from facility import relative_transform
    from integrity_report import finite_vector

    if script == LOCAL_NEXT_SUPPLEMENT["scp330"][1]:
        # Bowl geometry comes from the already pinned exact collider source join.
        return {}, []
    tree = ex.typetree(reader, script)
    if tree is None:
        return {}, ["typetree"]
    settings, missing = {}, []

    def number(name, raw):
        value = tree.get(raw)
        if type(value) not in (int, float) or not math.isfinite(value) or value < 0:
            missing.append(name)
        else:
            settings[name] = value

    if script == LOCAL_SUPPLEMENT["breakable_glass"][1]:
        number("Health", "<Health>k__BackingField")
        value = tree.get("_preventScpDamage")
        if type(value) not in (bool, int) or value not in (0, 1):
            missing.append("_preventScpDamage")
        else:
            settings["_preventScpDamage"] = bool(value)
    elif script == LOCAL_SUPPLEMENT["landline"][1]:
        for name, raw in (
            ("max_ringing_time_before_busy", "_maxRingingTimeBeforeBusy"),
            ("on_disconnect_cooldown", "_onDisconnectCooldown"),
            ("audible_range", "_audibleRange"),
            ("auto_hangup_without_usage_time", "_autoHangupWithoutUsageTime"),
        ):
            number(name, raw)
        name = "transmitter_volume_over_distance"
        try:
            curve = _curve(tree.get("_transmitterVolumeOverDistance"))
        except KeyError:
            curve = None
        def valid_key(key):
            return (all(type(key[field]) in (int, float) and math.isfinite(key[field])
                        for field in ("time", "value", "inWeight", "outWeight"))
                    and all((type(key[field]) in (int, float) and math.isfinite(key[field]))
                            or key[field] in ("Infinity", "-Infinity")
                            for field in ("inSlope", "outSlope"))
                    and type(key["weightedMode"]) is int and key["weightedMode"] in range(4))

        if not curve or not curve["keys"] or not all(valid_key(key) for key in curve["keys"]):
            missing.append(name)
        else:
            settings[name] = curve
    elif script == LOCAL_SUPPLEMENT["workstation"][1]:
        ref = tree.get("ActivateCollider")
        if not isinstance(ref, dict) or not ref.get("m_PathID"):
            missing.append("activate_collider")
        else:
            target = ex.pptr(reader, ref).deref()
            target_go = (ex.game_object(target) if target.type.name == "MonoBehaviour"
                         and ex.script_name(target) == SCRIPT_COLLIDER else None)
            if target_go is None:
                missing.append("activate_collider")
            else:
                pose = relative_transform(ex, reader, ref, go)
                if (pose is None or not finite_vector(pose.get("local_position"), 3)
                        or not finite_vector(pose.get("local_rotation"), 4)):
                    missing.append("activate_collider")
                else:
                    settings["activate_collider"] = {
                        "component_source": _local_component_source(target),
                        "path": _path_from_root(target_go)[1], **pose,
                    }
    elif script == LOCAL_SUPPLEMENT["audio_log"][1]:
        number("_clipSkipSeconds", "_clipSkipSeconds")
        number("_audioDuration", "_audioDuration")
    elif script == "Snowpile":
        uses = tree.get("_remainingUses")
        if type(uses) is not int or uses < 0:
            missing.append("_remainingUses")
        else:
            settings["_remainingUses"] = uses
        regenerate = tree.get("_regenerate")
        if type(regenerate) not in (bool, int) or regenerate not in (0, 1):
            missing.append("_regenerate")
        else:
            settings["_regenerate"] = bool(regenerate)
        number("_regenerationDuration", "_regenerationDuration")
    elif script in {LOCAL_NEXT_SUPPLEMENT["tesla"][1], LOCAL_NEXT_SUPPLEMENT["scp914"][1]}:
        is_tesla = script == LOCAL_NEXT_SUPPLEMENT["tesla"][1]
        numbers = (("sizeOfTrigger", "distanceToIdle", "windupTime", "cooldownTime", "InactiveTime")
                   if is_tesla else ("KnobChangeCooldown", "TotalSequenceTime", "DoorCloseTime",
                                     "ItemUpgradeTime", "DoorOpenTime"))
        for name in numbers:
            number(name, name)
        name = "sizeOfKiller" if is_tesla else "ChamberSize"
        value = tree.get(name)
        vector = [value.get(axis) for axis in "xyz"] if isinstance(value, dict) else None
        if not finite_vector(vector, 3) or any(v < 0 for v in vector):
            missing.append(name)
        else:
            settings[name] = vector
        if not is_tesla:
            room_root = _path_from_root(go)[0]
            for name in ("IntakeChamber", "OutputChamber"):
                ref = tree.get(f"<{name}>k__BackingField")
                if not isinstance(ref, dict) or not ref.get("m_PathID"):
                    missing.append(name)
                    continue
                target = ex.pptr(reader, ref).deref()
                if target.type.name not in ("Transform", "RectTransform"):
                    missing.append(name)
                    continue
                target_go = target.read().m_GameObject.read()
                root, path = _path_from_root(target_go)
                pose = relative_transform(ex, reader, ref, go)
                if (root != room_root or pose is None or not finite_vector(pose.get("local_position"), 3)
                        or not finite_vector(pose.get("local_rotation"), 4)):
                    missing.append(name)
                else:
                    settings[name] = {"transform_source": _local_component_source(target), "path": path, **pose}
            doors = tree.get("Doors")
            if not isinstance(doors, list) or not doors:
                missing.append("Doors")
            else:
                refs = []
                for ref in doors:
                    if not isinstance(ref, dict) or not ref.get("m_PathID"):
                        missing.append("Doors.ref")
                        continue
                    target = ex.pptr(reader, ref).deref()
                    target_go = (ex.game_object(target) if target.type.name == "MonoBehaviour"
                                 and ex.script_name(target) in LOCAL_DOORS else None)
                    if target_go is None or _path_from_root(target_go)[0] != room_root:
                        missing.append("Doors.owner")
                        continue
                    refs.append({"component_source": _local_component_source(target),
                                 "path": _path_from_root(target_go)[1]})
                settings["Doors"] = refs
    return settings, missing


def local_residual_cohort(previous, accepted, accepted_next, expected_digest):
    import hashlib
    coverage = previous["coverage"]
    prior = {row["source_key"]: row for row in previous["excluded"]}
    if (previous.get("complete_runtime") is not False or len(prior) != len(previous["excluded"])
            or len(prior) != coverage["excluded"]
            or coverage["selected"] + coverage["excluded"] != coverage["room_identity_sources"]):
        raise ValueError("invalid prior residual coverage")
    covered = set()
    for supplement in (accepted, accepted_next):
        counts = supplement["coverage"]
        if (supplement.get("complete_runtime") is not False
                or counts["room_identity_sources"] != coverage["room_identity_sources"]
                or counts["selected"] != len(supplement["nested"]) or counts["eligible"] != counts["selected"]
                or counts["excluded"] or supplement["excluded"]
                or supplement["missing_fields"] or supplement["typetree_failures"]):
            raise ValueError("invalid accepted residual coverage")
        for row in supplement["nested"]:
            source = row["source_key"]
            if (source in covered or source not in prior
                    or any(prior[source][key] != row[key] for key in ("room_key", "path"))):
                raise ValueError(f"accepted residual source/owner mismatch: {source}")
            covered.add(source)
    rows = sorted((row for source, row in prior.items() if source not in covered),
                  key=lambda row: row["source_key"])
    digest = hashlib.sha256(json.dumps(rows, sort_keys=True, separators=(",", ":"),
                                       ensure_ascii=True).encode("utf-8")).hexdigest()
    if not rows or digest != expected_digest.lower():
        raise ValueError(f"residual cohort digest mismatch: {digest}")
    return rows


def extract_local_gameplay(ex, mapgen, colliders, elevators, supplement=None, residual=None):
    """Project known room-local objects only; never produce a runtime template bundle."""
    from integrity_report import audit
    sources = _local_sources(mapgen)
    if supplement is not None and residual is not None:
        raise ValueError("cannot combine supplement and residual cohorts")
    cohort = None
    rows = supplement if residual is None else residual
    if rows is not None:
        cohort = {row["source_key"]: row for row in rows}
        if len(cohort) != len(rows):
            raise ValueError("duplicate supplement source")
        for source, row in cohort.items():
            if source not in sources or (supplement is not None and row["category"] not in LOCAL_ALL_SUPPLEMENT):
                raise ValueError(f"unknown supplement source: {source}")
            room_key, _, entry = sources[source]
            if room_key != row["room_key"] or entry["path"] != row["path"]:
                raise ValueError(f"supplement owner/path mismatch: {source}")
    eligible = sources if cohort is None else {key: sources[key] for key in cohort}
    reused = []
    if residual is not None:
        lockers = {}
        for room_key, room in mapgen["rooms"].items():
            for index, locker in enumerate(room["lockers"]):
                key = (room_key, locker["path"])
                if key in lockers:
                    raise ValueError(f"duplicate embedded locker owner/path: {key}")
                lockers[key] = index
        eligible = dict(eligible)
        for source, (room_key, _, entry) in sorted(eligible.items()):
            key = (room_key, entry["path"])
            if key in lockers:
                reused.append({"source_key": source, "room_key": room_key, "path": entry["path"],
                               "mapgen_locker_index": lockers[key]})
        for row in reused:
            del eligible[row["source_key"]]
    chambers = {}
    for row in elevators["custom"]:
        group = row["group"]
        if type(group) is not int or group in chambers:
            raise ValueError(f"invalid or duplicate local elevator group: {group}")
        chambers[group] = row["chamber"]
    files = sorted({source.rsplit(":", 1)[0] for source in eligible})
    asset_files = {}
    for file in ex.load(*files).files.values() if files else ():
        if file.name not in files:
            continue
        if file.name in asset_files:
            raise ValueError(f"duplicate loaded asset file: {file.name}")
        asset_files[file.name] = file
    if set(asset_files) != set(files):
        raise ValueError("loaded room-local asset cohort differs from requested files")

    nested, excluded, field_gaps = [], [], []
    selected = set()
    for source, (room_key, root, entry) in sorted(eligible.items()):
        file, path_id = source.rsplit(":", 1)
        reader = asset_files[file].objects.get(int(path_id))
        if reader is None or reader.type.name != "MonoBehaviour" or ex.script_name(reader) != SCRIPT_IDENTITY:
            raise ValueError(f"missing exact room-local identity: {source}")
        go = ex.game_object(reader)
        if go is None or _path_from_root(go) != (root, entry["path"]) or go.m_Name != entry["object"]:
            raise ValueError(f"room-local owner/path mismatch: {source}")
        components = []
        expected_script = None if supplement is None else LOCAL_ALL_SUPPLEMENT[cohort[source]["category"]][1]
        candidates = []
        for comp in go.m_Component:
            candidate = comp.component.deref()
            if candidate.type.name != "MonoBehaviour":
                continue
            script = ex.script_name(candidate)
            allowed = (script in LOCAL_RESIDUAL_SCRIPTS if residual is not None else
                       script in LOCAL_GAMEPLAY if expected_script is None else script == expected_script)
            if allowed:
                candidates.append((candidate, script))
        if residual is not None and len({script for _, script in candidates}) != len(candidates):
            excluded.append({"source_key": source, "room_key": room_key, "path": entry["path"],
                             "reason": "duplicate reviewed direct class"})
            continue
        for candidate, script in candidates:
            if residual is not None:
                if script in LOCAL_GAMEPLAY:
                    settings, missing = _local_settings(ex, candidate, script, go, chambers)
                else:
                    settings, missing = _local_supplement_settings(ex, candidate, script, go)
            elif expected_script is None:
                settings, missing = _local_settings(ex, candidate, script, go, chambers)
            else:
                if components:
                    raise ValueError(f"ambiguous direct supplement component: {source}")
                settings, missing = _local_supplement_settings(ex, candidate, script, go)
            components.append({"script": script, "component_source": _local_component_source(candidate),
                               "settings": settings})
            field_gaps.extend({"source_key": source, "script": script, "field": name} for name in missing)
        if not components:
            exclusion = {"source_key": source, "room_key": room_key, "path": entry["path"]}
            if expected_script is not None:
                exclusion.update(category=cohort[source]["category"], reason="direct class absent")
            elif residual is not None:
                exclusion["reason"] = "no reviewed direct ordinary component"
            excluded.append(exclusion)
            continue
        tree = ex.typetree(reader, SCRIPT_IDENTITY)
        if tree is None or "_assetId" not in tree:
            raise ValueError(f"missing local asset identity: {source}")
        selected.add(source)
        nested.append({
            **{name: entry[name] for name in ("source_key", "path", "object", "local_position",
                                              "local_rotation", "local_scale", "active", "active_self")},
            "root": root, "room_key": room_key, "asset_id": tree["_assetId"], "components": components,
        })

    if not selected and cohort is None:
        raise ValueError("no selected ordinary local objects")
    field_gaps.extend(_local_composite_gaps(nested))
    for row in nested:
        for component in row["components"]:
            if component["script"] != LOCAL_NEXT_SUPPLEMENT["scp330"][1]:
                continue
            bowl = []
            for index, shape in enumerate(colliders["prefabs"][f"room:{row['room_key']}"]):
                if shape.get("identity_source") == row["source_key"] and shape.get("identity") == row["path"]:
                    bowl.append({"collider_index": index, "path": shape["path"], "shape": shape["shape"]})
            if bowl:
                component["settings"]["bowl_colliders"] = bowl
            else:
                field_gaps.append({"source_key": row["source_key"], "script": component["script"],
                                   "field": "bowl_colliders"})
    room_projection = {"rooms": {
        key: {**room, "identities": [row for row in room["identities"] if row["source_key"] in selected]}
        for key, room in mapgen["rooms"].items()
    }}
    projected_colliders = {"prefabs": {}}
    collider_count = selected_collider_count = 0
    for key in mapgen["rooms"]:
        owner = f"room:{key}"
        if owner not in colliders["prefabs"]:
            raise ValueError(f"missing room collider cohort: {key}")
        rows = colliders["prefabs"][owner]
        collider_count += len(rows)
        chosen = [row for row in rows if row.get("identity_source") in selected]
        for row in chosen:
            source = row["identity_source"]
            expected_room, _, entry = sources[source]
            if key != expected_room or row.get("identity") != entry["path"]:
                raise ValueError(f"exact collider owner/source mismatch: {source}")
        selected_collider_count += len(chosen)
        projected_colliders["prefabs"][owner] = chosen
    report = audit(room_projection, {"nested": nested}, projected_colliders)
    counts = report["counts"]
    if (counts["resolved"] != len(selected)
            or counts["resolved_collider_sources"] != selected_collider_count
            or counts["invalid_transforms"] or counts["duplicate_identity_keys"]
            or counts["unmapped_collider_sources"] or counts["missing"] or counts["ambiguous"]):
        raise ValueError("local identity/collider projection audit failed")
    coverage = {"room_identity_sources": len(sources), "selected": len(selected),
                "excluded": len(excluded), "room_colliders": collider_count,
                "selected_collider_sources": selected_collider_count}
    if cohort is not None:
        coverage.update(eligible=len(cohort), outside_scope=len(sources) - len(cohort))
    if residual is not None:
        coverage.update(examined=len(eligible), reused=len(reused))
    result = {
        "complete_runtime": False,
        "scope": ("direct authored room-local gameplay components only" if cohort is None
                  else "exact residual ordinary direct-header selection" if residual is not None
                  else "explicit ordinary supplement cohort only"),
        "coverage": coverage,
        "nested": nested, "excluded": excluded, "missing_fields": field_gaps,
        "integrity": report, "typetree_failures": dict(ex.failures),
    }
    if residual is not None:
        result["reused_mapgen_lockers"] = reused
    return result


LOCAL_NATIVE_STRUCTURE = {"Transform", "RectTransform", "MeshFilter", "CanvasRenderer", "Rigidbody"}
LOCAL_NATIVE_PRESENTATION = {
    "MeshRenderer", "SkinnedMeshRenderer", "LODGroup", "Animator", "Animation", "Light",
    "ParticleSystem", "ParticleSystemRenderer", "Canvas", "SpriteRenderer", "AudioSource",
}
LOCAL_NATIVE_COLLIDER = {
    "BoxCollider", "MeshCollider", "SphereCollider", "CapsuleCollider", "TerrainCollider",
    "WheelCollider", "CharacterController",
}
LOCAL_NATIVE_ENABLED = LOCAL_NATIVE_COLLIDER | {
    "MeshRenderer", "SkinnedMeshRenderer", "Animator", "Animation", "Light",
    "ParticleSystemRenderer", "Canvas", "SpriteRenderer", "AudioSource",
}
LOCAL_CLASSIFIER_CONTAINERS = {
    "MapGeneration.RoomIdentifier", "MapGeneration.Rooms.MultiLevelRoomIdentifier",
    "MapGeneration.SpawnableRoom", "MapGeneration.Distributors.Locker",
    "MapGeneration.Distributors.PedestalScpLocker", "MapGeneration.Distributors.ExperimentalWeaponLocker",
    "InventorySystem.Items.MicroHID.MicroHIDPedestal",
}
LOCAL_CLASSIFIER_GAMEPLAY = LOCAL_RESIDUAL_SCRIPTS | {
    ALARM_COMPONENT, ALARM_SYNC, *ALARM_TRIGGERS,
    "Hazards.BarbedWireHazard", "MapGeneration.Distributors.EmergencyGenerator",
}


def local_classifier_cohort(residual, expected_digest):
    import hashlib

    coverage = residual["coverage"]
    rows = sorted(residual["excluded"], key=lambda row: row["source_key"])
    if (residual.get("complete_runtime") is not False or len(rows) != coverage["excluded"]
            or coverage["selected"] + coverage["excluded"] != coverage["examined"]
            or coverage["examined"] + coverage["reused"] != coverage["eligible"]
            or coverage["eligible"] + coverage["outside_scope"] != coverage["room_identity_sources"]):
        raise ValueError("invalid classifier residual coverage")
    all_sources = [row["source_key"] for row in rows + residual["nested"] + residual["reused_mapgen_lockers"]]
    if len(all_sources) != coverage["eligible"] or len(set(all_sources)) != len(all_sources):
        raise ValueError("duplicate or incomplete classifier source cohort")
    if any(row["reason"] != "no reviewed direct ordinary component" for row in rows):
        raise ValueError("classifier expects only prior unreviewed direct objects")
    digest = hashlib.sha256(json.dumps(rows, sort_keys=True, separators=(",", ":"),
                                       ensure_ascii=True).encode("utf-8")).hexdigest()
    if not rows or digest != expected_digest.lower():
        raise ValueError(f"classifier source digest mismatch: {digest}")
    return rows


def classify_local_headers(native, gameplay, containers, unknown, missing_flags, collider_count):
    """Classify direct evidence only; never infer descendant or stock template dispensability."""
    if unknown or missing_flags or len(set(gameplay)) != len(gameplay) or len(set(containers)) != len(containers):
        return "genuinely_unknown", "unreviewed or incomplete direct evidence"
    if gameplay:
        return "requires_ordinary_exporter_support", "reviewed direct ordinary game class"
    if containers:
        return "requires_ordinary_exporter_support", "container header without independently verified typed owner join"
    if collider_count:
        return "container_auxiliary", "exact existing associated collider geometry"
    if any(name in LOCAL_NATIVE_COLLIDER or name == "Rigidbody" for name in native):
        return "genuinely_unknown", "direct physical component without exact exported collider association"
    if any(name in LOCAL_NATIVE_PRESENTATION for name in native):
        return "decorative", "reviewed direct presentation headers only"
    return "no_standalone_game_logic", "only reviewed direct structural headers"


def _classifier_prior(mapgen, colliders, identities):
    from collections import defaultdict

    by_path = defaultdict(list)
    for room_key, room in mapgen["rooms"].items():
        for row in room["identities"]:
            by_path[(room["prefab"], row["path"])].append((room_key, row))
    templates = defaultdict(list)
    known = LOCAL_CLASSIFIER_GAMEPLAY | LOCAL_CLASSIFIER_CONTAINERS
    for template in identities["nested"]:
        templates[(template["root"], template["path"])].append({
            "source_key": template.get("source_key"),
            "known_ordinary_template_classes": sorted({b["script"] for b in template.get("behaviours", [])
                                                       if b.get("script") in known}),
        })

    def lookup(root, path, source):
        matches = by_path.get((root, path), [])
        older_templates = templates.get((root, path), [])
        result = {"native_direct_headers": "unavailable from historical saved fixture"}
        if len(matches) != 1 or len(older_templates) != 1:
            result["semantic_match"] = "ambiguous" if len(matches) > 1 or len(older_templates) > 1 else "missing"
            return result
        room_key, row = matches[0]
        prior_source = row.get("source_key")
        template = older_templates[0]
        result.update(semantic_match="unique", prior_source_key=prior_source,
                      source_id_changed=(prior_source != source) if prior_source else None)
        if not prior_source or template["source_key"] != prior_source:
            result["template_source_match"] = "unavailable or inconsistent"
            return result
        result.update(template_source_match="exact", known_ordinary_template_classes=template["known_ordinary_template_classes"])
        shapes = colliders["prefabs"].get(f"room:{room_key}")
        if shapes is None:
            result["collider_count"] = None
            result["collider_count_status"] = "prior geometry unavailable"
        else:
            associated = [c for c in shapes if c.get("identity_source") == prior_source]
            if (any(c.get("identity") != path for c in associated)
                    or any(c.get("identity") == path and not c.get("identity_source") for c in shapes)):
                result["collider_count"] = None
                result["collider_count_status"] = "prior exact source association unavailable"
            else:
                result["collider_count"] = len(associated)
                result["collider_count_status"] = "pinned prior exact rows only"
        return result

    return lookup


def extract_local_classifier(ex, mapgen, colliders, cohort, prior_mapgen, prior_colliders, prior_identities):
    from collections import Counter

    sources = _local_sources(mapgen)
    files = sorted({row["source_key"].rsplit(":", 1)[0] for row in cohort})
    assets = {}
    for file in ex.load(*files).files.values():
        if file.name not in files:
            continue
        if file.name in assets:
            raise ValueError(f"duplicate classifier asset file: {file.name}")
        assets[file.name] = file
    if set(assets) != set(files):
        raise ValueError("classifier loaded asset cohort differs")
    prior = _classifier_prior(prior_mapgen, prior_colliders, prior_identities)
    rows = []
    for expected in cohort:
        source = expected["source_key"]
        room_key, root, entry = sources[source]
        if (room_key, entry["path"]) != (expected["room_key"], expected["path"]):
            raise ValueError(f"classifier owner/path mismatch: {source}")
        file, path_id = source.rsplit(":", 1)
        reader = assets[file].objects.get(int(path_id))
        if reader is None or reader.type.name != "MonoBehaviour" or ex.script_name(reader) != SCRIPT_IDENTITY:
            raise ValueError(f"missing exact classifier identity: {source}")
        go = ex.game_object(reader)
        if go is None or _path_from_root(go) != (root, entry["path"]) or go.m_Name != entry["object"]:
            raise ValueError(f"classifier raw owner/path mismatch: {source}")
        native, gameplay, containers, flags = [], [], [], []
        unknown = Counter()
        missing_flags = []
        markers = 0
        for comp in go.m_Component:
            candidate = comp.component.deref()
            kind = candidate.type.name
            if kind == "MonoBehaviour":
                script = ex.script_name(candidate)
                if script == SCRIPT_IDENTITY:
                    markers += 1
                elif script in LOCAL_CLASSIFIER_GAMEPLAY:
                    gameplay.append(script)
                elif script in LOCAL_CLASSIFIER_CONTAINERS:
                    containers.append(script)
                else:
                    unknown["unreviewed_mono"] += 1
            elif kind in LOCAL_NATIVE_STRUCTURE | LOCAL_NATIVE_PRESENTATION | LOCAL_NATIVE_COLLIDER:
                native.append(kind)
                if kind in LOCAL_NATIVE_ENABLED:
                    try:
                        value = candidate.read_typetree().get("m_Enabled")
                    except Exception:
                        value = None
                    if type(value) not in (int, bool) or value not in (0, 1):
                        missing_flags.append(kind)
                    else:
                        flags.append({"type": kind, "enabled": bool(value)})
            else:
                unknown["unreviewed_native"] += 1
        if markers != 1:
            unknown["identity_marker_count"] = markers
        transforms = native.count("Transform") + native.count("RectTransform")
        if transforms != 1:
            unknown["transform_header_count"] = transforms
        geometry = colliders["prefabs"].get(f"room:{room_key}")
        if geometry is None:
            raise ValueError(f"missing classifier collider owner: {room_key}")
        joined = [row for row in geometry if row.get("identity_source") == source]
        if any(row.get("identity") != entry["path"] for row in joined):
            raise ValueError(f"classifier exact collider source mismatch: {source}")
        category, reason = classify_local_headers(native, gameplay, containers, unknown, missing_flags, len(joined))
        row = {
            "source_key": source, "room_key": room_key, "root": root, "path": entry["path"],
            "active_self": bool(go.m_IsActive), "category": category, "reason": reason,
            "known_native_counts": dict(sorted(Counter(native).items())),
            "known_gameplay_headers": sorted(gameplay), "known_container_headers": sorted(containers),
            "native_enabled": flags, "missing_native_enabled": sorted(missing_flags), "unknown_counts": dict(unknown),
            "associated_collider_count": len(joined), "associated_triggers": sum(bool(r.get("trigger")) for r in joined),
            "stock_representation_requirement": "map_objects template lookup required when room instantiated; unresolved",
            "prior_comparison": prior(root, entry["path"], source),
        }
        if any(script in {ALARM_COMPONENT, ALARM_SYNC, *ALARM_TRIGGERS} for script in gameplay):
            row["reviewed_alarm_header_group"] = (
                gameplay.count(ALARM_COMPONENT) == gameplay.count(ALARM_SYNC) == 1
                and any(gameplay.count(trigger) == 1 for trigger in ALARM_TRIGGERS))
        rows.append(row)
    return {
        "complete_runtime": False, "scope": "exact direct ordinary classifier only; no descendant or stock claim",
        "coverage": {"examined": len(rows), "categories": dict(sorted(Counter(r["category"] for r in rows).items()))},
        "rows": rows,
    }


def local_alarm_cohort(classification, expected_digest):
    import hashlib

    rows = classification["rows"]
    sources = [row["source_key"] for row in rows]
    if (classification.get("complete_runtime") is not False
            or len(sources) != len(set(sources))
            or len(rows) != classification["coverage"]["examined"]):
        raise ValueError("invalid local alarm classifier prerequisite")
    selected = sorted((row for row in rows if row.get("reviewed_alarm_header_group") is True),
                      key=lambda row: row["source_key"])
    expected_headers = {ALARM_COMPONENT, ALARM_SYNC, *ALARM_TRIGGERS}
    for row in selected:
        if (row["category"] != "requires_ordinary_exporter_support" or row["unknown_counts"]
                or set(row["known_gameplay_headers"]) != expected_headers
                or len(row["known_gameplay_headers"]) != len(expected_headers)
                or row["known_container_headers"] or row["missing_native_enabled"]):
            raise ValueError("unresolved local alarm header group")
    projection = [{k: row[k] for k in ("source_key", "room_key", "root", "path")} for row in selected]
    digest = hashlib.sha256(json.dumps(projection, sort_keys=True, separators=(",", ":"),
                                      ensure_ascii=True).encode("utf-8")).hexdigest()
    if not projection or digest != expected_digest.lower():
        raise ValueError(f"local alarm cohort mismatch: {digest}")
    return selected


def local_alarm_markers(ex, go):
    """Use only the generic component enabled flag on four reviewed direct classes."""
    flags = {}
    reviewed = {ALARM_COMPONENT, ALARM_SYNC, *ALARM_TRIGGERS}
    for member in go.m_Component:
        component = member.component.deref()
        if component.type.name != "MonoBehaviour":
            continue
        script = ex.script_name(component)
        if script == SCRIPT_IDENTITY:
            continue
        if script not in reviewed or script in flags:
            return None, "unreviewed or duplicate direct component"
        try:
            enabled = component.get_raw_data()[12]
        except Exception:
            return None, "generic component flag unavailable"
        if enabled not in (0, 1):
            return None, "invalid generic component flag"
        flags[script] = enabled == 1
    if set(flags) != reviewed:
        return None, "missing reviewed direct component"
    if not flags[ALARM_COMPONENT] or not flags[ALARM_SYNC]:
        return None, "ordinary alarm group not enabled"
    return {marker: flags[script] for script, marker in ALARM_TRIGGERS.items()}, None


def extract_local_alarms(ex, mapgen, colliders, cohort, prior_identities):
    from collections import Counter

    sources = _local_sources(mapgen)
    files = sorted({row["source_key"].rsplit(":", 1)[0] for row in cohort})
    assets = {}
    for file in ex.load(*files).files.values():
        if file.name in files:
            if file.name in assets:
                raise ValueError("duplicate local alarm asset")
            assets[file.name] = file
    if set(assets) != set(files):
        raise ValueError("local alarm asset cohort differs")
    prior = {}
    for row in prior_identities["nested"]:
        key = (row["root"], row["path"], row.get("source_key"))
        if key in prior:
            prior[key] = None
        else:
            prior[key] = row
    rows = []
    for expected in cohort:
        source = expected["source_key"]
        room_key, root, entry = sources[source]
        path = entry["path"]
        if (room_key, root, path) != (expected["room_key"], expected["root"], expected["path"]):
            raise ValueError("local alarm owner/path mismatch")
        file, path_id = source.rsplit(":", 1)
        reader = assets[file].objects.get(int(path_id))
        if reader is None or reader.type.name != "MonoBehaviour" or ex.script_name(reader) != SCRIPT_IDENTITY:
            raise ValueError("local alarm source identity mismatch")
        go = ex.game_object(reader)
        if (go is None or _path_from_root(go) != (root, path) or go.m_Name != entry["object"]
                or bool(go.m_IsActive) != expected["active_self"]):
            raise ValueError("local alarm raw owner mismatch")
        geometry = colliders["prefabs"][f"room:{room_key}"]
        joined = [r for r in geometry if r.get("identity_source") == source]
        if (any(r.get("identity") != path for r in joined)
                or any(r.get("identity") == path and not r.get("identity_source") for r in geometry)
                or len(joined) != expected["associated_collider_count"]
                or sum(bool(r.get("trigger")) for r in joined) != expected["associated_triggers"]):
            raise ValueError("local alarm geometry mismatch")
        markers, gap = local_alarm_markers(ex, go)
        comparison = expected["prior_comparison"]
        old = prior.get((root, path, comparison.get("prior_source_key")))
        previous = None
        if old is not None and comparison.get("template_source_match") == "exact":
            components = [b for b in old.get("behaviours", ()) if b.get("script") == ALARM_SYNC]
            if len(components) == 1:
                settings = components[0].get("settings", {})
                if all(type(settings.get(marker)) is bool for marker in ALARM_TRIGGERS.values()):
                    previous = {marker: settings[marker] for marker in ALARM_TRIGGERS.values()}
        comparison_status = ("unavailable" if previous is None or markers is None else
                             "equal" if markers == previous else "changed")
        rows.append({"source_key": source, "room_key": room_key, "root": root, "path": path,
                     "associated_collider_count": len(joined), "markers": markers, "gap": gap,
                     "prior_markers": previous, "prior_comparison": comparison_status,
                     "stock_representation_requirement": "unresolved"})
    return {"complete_runtime": False, "scope": "ordinary local alarm trigger markers only",
            "coverage": {"examined": len(rows), "resolved": sum(r["gap"] is None for r in rows),
                         "prior_comparison": dict(sorted(Counter(r["prior_comparison"] for r in rows).items()))},
            "rows": rows}


def local_barbed_wire(classification, mapgen, colliders, prior_mapgen, prior_colliders):
    """Project one approved ordinary hazard from already verified direct/geometry data."""
    import math

    script = "Hazards.BarbedWireHazard"
    path = "SurfaceZone_ArtPass/SZ_Offset/SZ_EXTERIOR/SZ_Exterior_Colliders/Barbed Wire"
    selected = [r for r in classification["rows"] if script in r.get("known_gameplay_headers", [])]
    if len(selected) != 1 or classification.get("complete_runtime") is not False:
        raise ValueError("unresolved local BarbedWire cohort")
    row = selected[0]
    if (row["known_gameplay_headers"] != [script] or row["unknown_counts"]
            or row["known_container_headers"] or row["missing_native_enabled"]
            or row["category"] != "requires_ordinary_exporter_support" or not row["active_self"]
            or row["path"] != path or row["associated_collider_count"] != 1
            or row["associated_triggers"] != 1
            or row["native_enabled"] != [{"type": "BoxCollider", "enabled": True}]):
        raise ValueError("unresolved local BarbedWire direct evidence")

    def geometry(sources, shapes, source, expected_room=None):
        room, root, entry = sources[source]
        if root != row["root"] or entry["path"] != path or not entry["active"]:
            raise ValueError("local BarbedWire owner/path mismatch")
        if expected_room is not None and room != expected_room:
            raise ValueError("local BarbedWire room mismatch")
        owner = shapes["prefabs"][f"room:{room}"]
        associated = [s for s in owner if s.get("identity_source") == source]
        if (len(associated) != 1 or any(s.get("identity") == path and not s.get("identity_source")
                                      for s in owner)):
            raise ValueError("local BarbedWire collider association mismatch")
        shape = associated[0]
        if (shape.get("identity") != path or shape.get("path") != path
                or shape.get("shape") != "box" or shape.get("trigger") is not True):
            raise ValueError("local BarbedWire expected trigger box")
        for field, count in (("matrix", 12), ("center", 3), ("size", 3)):
            values = shape.get(field)
            if (not isinstance(values, list) or len(values) != count
                    or any(type(v) not in (int, float) or not math.isfinite(v) for v in values)):
                raise ValueError("invalid local BarbedWire geometry")
        if any(v <= 0 for v in shape["size"]):
            raise ValueError("invalid local BarbedWire size")
        return {key: shape[key] for key in ("layer", "trigger", "matrix", "path", "shape", "center", "size")}

    current = geometry(_local_sources(mapgen), colliders, row["source_key"], row["room_key"])
    comparison = row["prior_comparison"]
    previous = None
    if comparison.get("template_source_match") == "exact" and comparison.get("semantic_match") == "unique":
        previous = geometry(_local_sources(prior_mapgen), prior_colliders, comparison["prior_source_key"])
    return {"complete_runtime": False, "scope": "local ordinary hazard rule and verified trigger geometry only",
            "source_key": row["source_key"], "room_key": row["room_key"], "path": path,
            "geometry": current, "effect_duration_seconds": 0.05,
            "duration_provenance": "existing BarbedWireHazard rule in sl-game/src/session/movement.rs",
            "prior_geometry_comparison": "unavailable" if previous is None else
            "equal" if current == previous else "changed", "stock_representation_requirement": "unresolved"}
