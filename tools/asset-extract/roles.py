"""Role prefabs: human roles (`HumanRole`) and SCPs (`FpcStandardScp`) with their spawnpoints.

Writes roles.json: for every HumanRole prefab, its `_roleId`, `_team`, whether its GameObject is
active (inactive roles are not loaded), and the spawnpoint handler's script with its
`RoomRoleSpawnpoint` entries. Also the movement module (speeds, character controller size),
the ragdoll prefab and, for SCPs, the subroutines in `SubroutineManagerModule.AllSubroutines`
order (their index + 1 is the `SyncIndex` of `SubroutineMessage`) with their plain fields.
"""

from __future__ import annotations

from pathlib import Path

from mapgen import _mul, _trs

SCRIPT_HUMAN_ROLE = "PlayerRoles.HumanRole"
# Playable SCP role classes: FpcStandardScp subclasses and Scp079Role (no FPC body).
SCP_ROLE_SCRIPTS = {
    "PlayerRoles.PlayableScps.Scp079.Scp079Role",
    "PlayerRoles.PlayableScps.Scp049.Scp049Role",
    "PlayerRoles.PlayableScps.Scp049.Zombies.ZombieRole",
    "PlayerRoles.PlayableScps.Scp096.Scp096Role",
    "PlayerRoles.PlayableScps.Scp106.Scp106Role",
    "PlayerRoles.PlayableScps.Scp1507.Scp1507Role",
    "PlayerRoles.PlayableScps.Scp173.Scp173Role",
    "PlayerRoles.PlayableScps.Scp3114.Scp3114Role",
    "PlayerRoles.PlayableScps.Scp939.Scp939Role",
    # 15.0: SCP-953 (FpcStandardScp subclass like the others above).
    "PlayerRoles.PlayableScps.Scp953.Scp953Role",
    # 15.0: the drivable Chaos car role (PlayerRoleBase, frame-relay subroutines).
    "PlayerRoles.ChaosCar.ChaosCarRole",
}


def _json_float(v):
    """Infinite tangents as strings, like mapgen.json (JSON has no infinity)."""
    if isinstance(v, float) and v in (float("inf"), float("-inf")):
        return "Infinity" if v > 0 else "-Infinity"
    return v


def _vec(v) -> list[float]:
    return [v["x"], v["y"], v["z"]]


def _spawnpoint(sp: dict) -> dict:
    return {
        "room": sp["_fName"],
        "zone": sp["_fZone"],
        "shape": sp["_fShape"],
        "local_point": _vec(sp["_localPoint"]),
        "look_angle": sp["_lookAngle"],
        "angle_variation": sp["_angleVar"],
        "width": sp["_width"],
        "length": sp["_length"],
        "width_points": sp["_wNum"],
        "length_points": sp["_lNum"],
        "require_distance_from": list(sp.get("_requireDistanceFrom") or []),
        "distance_required": sp.get("_distanceRequiredMeters", 0),
    }


def _handler(ex, obj, ref) -> dict | None:
    if not ref or not ref.get("m_PathID"):
        return None
    reader = ex.pptr(obj, ref).deref()
    handler_script = ex.script_name(reader)
    handler_tree = ex.typetree(reader, handler_script) or {}
    return {
        "script": handler_script,
        # Authored ConditionalSpawnpointHandler entries, kept separately from standard poses.
        "conditional_spawnpoints": [
            {
                "reason": entry["Condition"],
                "elevator_groups": [sp["_fGroup"] for sp in entry.get("ElevatorSpawnpoints", [])],
                "bulkhead_names": [sp["_fDoorName"] for sp in entry.get("BulkheadSpawnpoints", [])],
                "helicopter_count": len(entry.get("HelicopterSpawnpoints", [])),
            }
            for entry in handler_tree.get("_conditionalSpawnpoints", [])
        ],
        # StandardSpawnpointHandler lists spawnpoints; ScpStandardSpawnpoint has a single one.
        "spawnpoints": [_spawnpoint(sp) for sp in handler_tree.get("Spawnpoints") or []]
        + ([_spawnpoint(handler_tree["_roomSpawnpoint"])] if "_roomSpawnpoint" in handler_tree else []),
    }


def _hume_shield(ex, obj, ref) -> dict | None:
    """DynamicHumeShieldController: shield over health, regeneration rate and cooldown."""
    if not ref or not ref.get("m_PathID"):
        return None
    reader = ex.pptr(obj, ref).deref()
    script = ex.script_name(reader)
    tree = ex.typetree(reader, script) or {}
    curve = tree.get("ShieldOverHealth")
    return {
        "script": script,
        "curve": None if curve is None else {
            "keys": [
                {k: _json_float(key[k]) for k in ("time", "value", "inSlope", "outSlope", "weightedMode", "inWeight", "outWeight")}
                for key in curve["m_Curve"]
            ],
            "pre_infinity": curve["m_PreInfinity"],
            "post_infinity": curve["m_PostInfinity"],
        },
        "regeneration_rate": tree.get("RegenerationRate", 0.0),
        "regeneration_cooldown": tree.get("RegenerationCooldown", 0.0),
        "shield_break_sound": bool(tree.get("_shieldBreakSound", {}).get("m_PathID")),
    }


def _curve(value):
    """An AnimationCurve as `sl_mapgen::data::AnimationCurveData` reads it (keys / pre_infinity /
    post_infinity), with infinite tangents as strings. The raw Unity `m_Curve` form is not what
    the Rust curve evaluator deserializes."""
    if not value or "m_Curve" not in value:
        return None
    return {
        "keys": [
            {k: _json_float(key[k]) for k in ("time", "value", "inSlope", "outSlope", "weightedMode", "inWeight", "outWeight")}
            for key in value["m_Curve"]
        ],
        "pre_infinity": value["m_PreInfinity"],
        "post_infinity": value["m_PostInfinity"],
    }


def _plain(v):
    """Serialized values without object references (PPtrs) and what is left empty without them.
    AnimationCurves are converted to the keys/pre_infinity/post_infinity form the Rust side reads."""
    if isinstance(v, dict):
        if set(v) == {"m_FileID", "m_PathID"}:
            return None
        if "m_Curve" in v:
            return _curve(v)
        out = {k: p for k, p in ((k, _plain(x)) for k, x in v.items()) if p is not None and p != {}}
        return out
    if isinstance(v, list):
        return [p for p in (_plain(x) for x in v) if p is not None]
    return _json_float(v)


def _movement(ex, obj, ref) -> dict | None:
    """The FirstPersonMovementModule: speeds and the CharacterControllerSettingsPreset."""
    if not ref or not ref.get("m_PathID"):
        return None
    reader = ex.pptr(obj, ref).deref()
    script = ex.script_name(reader)
    tree = ex.typetree(reader, script) or {}
    out = {
        "script": script,
        "crouch_speed": tree.get("CrouchSpeed", 0.0),
        "sneak_speed": tree.get("SneakSpeed", 0.0),
        "walk_speed": tree.get("WalkSpeed", 0.0),
        "sprint_speed": tree.get("SprintSpeed", 0.0),
        "jump_speed": tree.get("JumpSpeed", 0.0),
        "crouch_height_ratio": tree.get("CrouchHeightRatio", 0.0),
        "fall_damage": _fall_damage(ex, reader, tree.get("FallDamageSettings")),
    }
    # Scp096MovementModule.UpdateSpeedAndOverrides switches jump speed during rage.
    if "_jumpSpeedRage" in tree:
        out["jump_speed_rage"] = tree["_jumpSpeedRage"]
    # Scp106MovementModule._stalkSpeed: the speed while submerged (not in the base module).
    if "_stalkSpeed" in tree:
        out["stalk_speed"] = tree["_stalkSpeed"]
    cc_ref = tree.get("CharacterControllerSettings")
    if cc_ref and cc_ref.get("m_PathID"):
        cc = ex.pptr(reader, cc_ref).deref()
        cc_tree = ex.typetree(cc, ex.script_name(cc)) or {}
        out["radius"] = cc_tree.get("Radius", 0.5)
        out["height"] = cc_tree.get("Height", 2.5)
        out["step_offset"] = cc_tree.get("StepOffset", 0.3)
        out["slope_limit"] = cc_tree.get("SlopeLimit", 45.0)
        out["skin_width"] = cc_tree.get("SkinWidth", 0.08)
        if "CameraOffset" in cc_tree:
            out["camera_offset"] = cc_tree["CameraOffset"]
        center = cc_tree.get("Center")
        if center is not None:
            out["controller_center"] = _vec(center)
    model_owner, model_ref = reader, tree.get("CharacterModelTemplate")
    if script.endswith("Scp953MovementModule"):
        # SCP-953's module references an empty placeholder model; the real
        # reveal model is the RevealForm disguise asset's `_modelTemplate`.
        reveal = _scp953_reveal_model(ex)
        if reveal is not None:
            model_owner, model_ref = reveal
    out["hitboxes"] = _hitboxes(ex, model_owner, model_ref)
    out["model"] = _hitbox_colliders(ex, model_owner, model_ref)
    footsteps = _footsteps(ex, model_owner, model_ref)
    if footsteps is not None:
        out["footsteps"] = footsteps
    antiwallclip = _antiwallclip(ex, model_owner, model_ref)
    if antiwallclip is not None:
        out["antiwallclip"] = antiwallclip
    submerge = _submerge_curves(ex, model_owner, model_ref)
    if submerge is not None:
        out["submerge_curves"] = submerge
    relocation = _flamingo_relocation(ex, reader, tree.get("CharacterModelTemplate"))
    if relocation is not None:
        out["flamingo_relocation"] = relocation
    return out


def _model_behaviours(ex, owner, ref):
    """Every MonoBehaviour reader in the model template hierarchy, root first."""
    if not ref or not ref.get("m_PathID"):
        return
    queue = [ex.pptr(owner, ref).deref().read()]
    while queue:
        go = queue.pop(0)
        for comp in go.m_Component:
            reader = comp.component.deref()
            if reader.type.name == "MonoBehaviour":
                yield reader
        transform = _transform(go)
        if transform is not None:
            queue.extend(child.read().m_GameObject.read() for child in transform.m_Children)


def _antiwallclip(ex, owner, ref):
    """`AntiWallclipSubcontroller` forward/back copy distances on the model."""
    for reader in _model_behaviours(ex, owner, ref):
        if not ex.script_name(reader).endswith("AntiWallclipSubcontroller"):
            continue
        tree = ex.typetree(reader, ex.script_name(reader)) or {}
        forward = tree.get("<ForwardDistance>k__BackingField")
        back = tree.get("<BackDistance>k__BackingField")
        if forward is not None and back is not None:
            return {"forward": forward, "back": back}
    return None


def _submerge_curves(ex, owner, ref):
    """`Scp106Model` submerge/appear offset curves (model-space Y over progress)."""
    for reader in _model_behaviours(ex, owner, ref):
        if not ex.script_name(reader).endswith("Scp106Model"):
            continue
        tree = ex.typetree(reader, ex.script_name(reader)) or {}
        submerge = _curve(tree.get("_submergeAnim"))
        appear = _curve(tree.get("_appearAnim"))
        if submerge is not None and appear is not None:
            return {"submerge": submerge, "appear": appear}
    return None


def _scp953_reveal_model(ex):
    """(owner reader, `_modelTemplate` ref) of the SCP-953 RevealForm asset."""
    cached = getattr(ex, "_scp953_reveal_model_cache", None)
    if cached is not None:
        return cached or None
    result = None
    try:
        from disguises import DISGUISE_BASE_TYPE, SCRIPT_FAST_RESOURCES

        env = ex.load("resources.assets")
        found = [
            (obj, ex.typetree(obj, script))
            for _, obj, script in ex.monobehaviours(env, {SCRIPT_FAST_RESOURCES})
        ]
        if len(found) == 1:
            db_obj, db = found[0]
            pair = next(
                p
                for p in db["_resources"]
                if p["TypeName"].split(",")[0].strip() == DISGUISE_BASE_TYPE
            )
            for ref in pair["Resources"]:
                asset = ex.pptr(db_obj, ref).deref()
                if not ex.script_name(asset).endswith("Scp953RevealForm"):
                    continue
                tree = ex.typetree(asset, ex.script_name(asset)) or {}
                model_ref = tree.get("_modelTemplate")
                if model_ref and model_ref.get("m_PathID"):
                    result = (asset, model_ref)
                break
    except Exception:  # noqa: BLE001 - reveal model is optional data
        result = None
    ex._scp953_reveal_model_cache = result or False
    return result


def _flamingo_relocation(ex, owner, ref):
    """Scp1507Model thresholds and relocation progress rate."""
    if not ref or not ref.get("m_PathID"):
        return None
    go = ex.pptr(owner, ref).deref().read()
    for comp in go.m_Component:
        reader = comp.component.deref()
        if reader.type.name != "MonoBehaviour":
            continue
        if ex.script_name(reader) != "PlayerRoles.PlayableScps.Scp1507.Scp1507Model":
            continue
        tree = ex.typetree(reader, ex.script_name(reader)) or {}
        return {"min_position": tree["_minPosDiff"],
                "min_angle": tree["_minAngularDiff"],
                "speed": tree["_relocationSpeed"]}
    return None


def _first_animator(go):
    for comp in go.m_Component:
        reader = comp.component.deref()
        if reader.type.name == "Animator":
            return reader
    transform = _transform(go)
    if transform is not None:
        for child in transform.m_Children:
            animator = _first_animator(child.read().m_GameObject.read())
            if animator is not None:
                return animator
    return None


def _footsteps(ex, owner, ref):
    """AnimatedCharacterModel: phase markers, range, and forward walk-layer cadence."""
    if not ref or not ref.get("m_PathID"):
        return None
    go = ex.pptr(owner, ref).deref().read()
    for comp in go.m_Component:
        reader = comp.component.deref()
        if reader.type.name != "MonoBehaviour":
            continue
        tree = ex.typetree(reader, ex.script_name(reader)) or {}
        if "_footstepTimes" in tree:
            break
    else:
        return None

    out = {"phases": tree["_footstepTimes"], "range": tree["_footstepLoudness"], "cycles": []}
    animator = _first_animator(go)
    if animator is None or not animator.read().m_Controller.m_PathID:
        return out
    controller = animator.read().m_Controller.deref()
    ctrl = controller.read_typetree()
    if "m_Controller" not in ctrl:
        return out
    names = dict(ctrl["m_TOS"])
    data = ctrl["m_Controller"]
    walk_layer = f"(RefId={tree['_walkLayer']['Value']})"
    for wrapped_layer in data["m_LayerArray"]:
        layer = wrapped_layer["data"]
        if not names.get(layer["m_Binding"], "").endswith(walk_layer):
            continue
        machine = data["m_StateMachineArray"][layer["m_StateMachineIndex"]]["data"]
        state = machine["m_StateConstantArray"][machine["m_DefaultState"]]["data"]
        if not state["m_Loop"] or names.get(state.get("m_SpeedParamID")) != "Speed":
            break
        # The first motion is the standing walk layer; synced layers supply alternate motions.
        for wrapped_blend in state["m_BlendTreeConstantArray"][:1]:
            nodes = wrapped_blend["data"]["m_NodeArray"]
            root = nodes[0]["data"]
            positions = root["m_Blend2dData"]["data"]["m_ChildPositionArray"]
            for child, pos in zip(root["m_ChildIndices"], positions):
                if pos["x"] != 0.0 or pos["y"] < 0.0:
                    continue
                clip_index = nodes[child]["data"]["m_ClipID"]
                if clip_index >= len(ctrl["m_AnimationClips"]):
                    continue
                clip = ex.pptr(controller, ctrl["m_AnimationClips"][clip_index]).deref().read()
                cycle = clip.m_MuscleClip
                seconds = (cycle.m_StopTime - cycle.m_StartTime) / state["m_Speed"]
                if seconds > 0.0:
                    out["cycles"].append({"speed": pos["y"], "seconds": seconds})
        out["cycles"].sort(key=lambda cycle: cycle["speed"])
        if out["cycles"]:
            out["speed_scale"] = _curve(tree.get("_walkVelocityScale"))
        break
    return out


def _fall_damage(ex, owner, ref) -> dict | None:
    """The module's `FallDamageSettings` ScriptableObject."""
    if not ref or not ref.get("m_PathID"):
        return None
    reader = ex.pptr(owner, ref).deref()
    tree = ex.typetree(reader, ex.script_name(reader)) or {}
    return {
        "name": reader.read().m_Name,
        "enabled": bool(tree.get("Enabled", 0)),
        "min_velocity": tree.get("MinVelocity", 0.0),
        "power": tree.get("Power", 0.0),
        "multiplier": tree.get("Multiplier", 0.0),
        "absolute": tree.get("Absolute", 0.0),
        "immunity_time": tree.get("ImmunityTime", 0.0),
        "max_damage": tree.get("MaxDamage", 0.0),
    }


def _hitboxes(ex, owner, ref) -> list[int]:
    """`CharacterModel.Hitboxes`: the HitboxType of each hardpoint flagged RefpointType.Hitbox
    (2), in `Hardpoints` order; a hitbox's index in this list is what shots refer to."""
    if not ref or not ref.get("m_PathID"):
        return []
    go = ex.pptr(owner, ref).deref().read()
    for comp in go.m_Component:
        reader = comp.component.deref()
        if reader.type.name != "MonoBehaviour":
            continue
        tree = ex.typetree(reader, ex.script_name(reader)) or {}
        if "Hardpoints" not in tree:
            continue
        out = []
        for hp in tree["Hardpoints"]:
            if not hp.get("m_PathID"):
                continue
            h = ex.pptr(reader, hp).deref()
            ht = ex.typetree(h, ex.script_name(h)) or {}
            if ht.get("Type", 0) & 2:
                out.append(ht.get("_dmgMultiplier", 0))
        return out
    return []


def _transform(go):
    for comp in go.m_Component:
        reader = comp.component.deref()
        if reader.type.name in ("Transform", "RectTransform"):
            return reader.read()
    return None


def _v(v) -> list[float]:
    return [v.x, v.y, v.z]


def _hitbox_colliders(ex, owner, ref) -> dict | None:
    """The character model's hitbox colliders in its default pose: the model root's local pose
    under the player (`CharacterModel.Setup` keeps the template's), and for every hitbox (index in
    `CharacterModel.Hitboxes`, `HitboxType`) the colliders of its GameObject with the matrix from
    the model root (3x4 rows, the root's scale included). Disabled colliders are kept: hitboxes
    switch them on and off themselves."""
    if not ref or not ref.get("m_PathID"):
        return None
    root = ex.pptr(owner, ref).deref().read()
    root_t = _transform(root)
    if root_t is None:
        return None
    s = root_t.m_LocalScale
    root_scale = [[s.x, 0, 0, 0], [0, s.y, 0, 0], [0, 0, s.z, 0], [0, 0, 0, 1]]
    root_id = root_t.object_reader.path_id

    def matrix_to_root(t):
        m = [[1, 0, 0, 0], [0, 1, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]]
        while t is not None and t.object_reader.path_id != root_id:
            m = _mul(_trs(t), m)
            father = t.m_Father
            t = father.read() if father and father.m_PathID else None
        return _mul(root_scale, m)

    colliders = []
    index = 0
    for comp in root.m_Component:
        reader = comp.component.deref()
        if reader.type.name != "MonoBehaviour":
            continue
        tree = ex.typetree(reader, ex.script_name(reader)) or {}
        if "Hardpoints" not in tree:
            continue
        for hp in tree["Hardpoints"]:
            if not hp.get("m_PathID"):
                continue
            h = ex.pptr(reader, hp).deref()
            ht = ex.typetree(h, ex.script_name(h)) or {}
            if not ht.get("Type", 0) & 2:
                continue
            go = h.read().m_GameObject.read()
            t = _transform(go)
            m = matrix_to_root(t)
            for c in go.m_Component:
                cr = c.component.deref()
                kind = cr.type.name
                if kind not in ("BoxCollider", "SphereCollider", "CapsuleCollider"):
                    continue
                col = cr.read()
                entry = {
                    "hitbox": index,
                    "type": ht.get("_dmgMultiplier", 0),
                    "matrix": [x for row in m[:3] for x in row],
                }
                if kind == "BoxCollider":
                    entry.update(shape="box", center=_v(col.m_Center), size=_v(col.m_Size))
                elif kind == "SphereCollider":
                    entry.update(shape="sphere", center=_v(col.m_Center), radius=col.m_Radius)
                else:
                    entry.update(shape="capsule", center=_v(col.m_Center), radius=col.m_Radius,
                                 height=col.m_Height, direction=col.m_Direction)
                colliders.append(entry)
            index += 1
        break
    p, r = root_t.m_LocalPosition, root_t.m_LocalRotation
    return {
        "prefab": root.m_Name,
        "local_position": [p.x, p.y, p.z],
        "local_rotation": [r.x, r.y, r.z, r.w],
        "colliders": colliders,
    }


def _ragdoll(ex, obj, ref) -> dict | None:
    """The BasicRagdoll prefab: its object (a network prefab) and the Transform that offsets it."""
    if not ref or not ref.get("m_PathID"):
        return None
    reader = ex.pptr(obj, ref).deref()
    go = ex.game_object(reader)
    if go is None:
        return None
    out = {"script": ex.script_name(reader), "object": go.m_Name}
    t = ex.transform_of(go)
    if t:
        out.update(t)
    try:
        for comp in go.m_Component:
            tr = comp.component.read()
            if tr.object_reader.type.name == "Transform":
                sc = tr.m_LocalScale
                out["local_scale"] = [sc.x, sc.y, sc.z]
    except Exception:  # noqa: BLE001
        pass
    return out


def _subroutines(ex, obj, ref) -> list[dict]:
    if not ref or not ref.get("m_PathID"):
        return []
    reader = ex.pptr(obj, ref).deref()
    tree = ex.typetree(reader, ex.script_name(reader)) or {}
    out = []
    for sref in tree.get("AllSubroutines") or []:
        sub = ex.pptr(reader, sref).deref()
        script = ex.script_name(sub)
        fields = _plain(ex.typetree(sub, script) or {})
        # Scp939AmnesticCloudAbility._instancePrefab is a PPtr to the cloud hazard prefab; its
        # balance fields (hold times, amnesia/pause durations, the range/duration curves, the
        # hazard area) live on that prefab, not on the subroutine. Inline them.
        if script.endswith("Scp939AmnesticCloudAbility"):
            raw = ex.typetree(sub, script) or {}
            inst_ref = raw.get("_instancePrefab")
            if inst_ref and inst_ref.get("m_PathID"):
                inst = ex.pptr(sub, inst_ref).deref()
                it = ex.typetree(inst, ex.script_name(inst)) or {}
                fields["instance"] = _plain({
                    k: it.get(k)
                    for k in (
                        "_minHoldTime", "_maxHoldTime", "_amnesiaDuration", "_pauseDuration",
                        "_destroyTime", "_rangeOverHeldTime", "_durationOverHeldTime",
                        "<MaxDistance>k__BackingField", "<MaxHeightDistance>k__BackingField",
                        "<SourceOffset>k__BackingField",
                    )
                })
        # _plain removes object references; the mimicry menu still needs their array length.
        if script.endswith(".EnvironmentalMimicry"):
            raw = ex.typetree(sub, script) or {}
            fields["sequence_count"] = len(raw.get("<Sequences>k__BackingField") or [])
        out.append({"script": script, "fields": fields})
    return out


def _head_point(ex, fpc, movement) -> list[float] | None:
    """`Scp096CharacterModel.Head` (the Face Target transform) in the model root's space, with
    the root's scale: the point `Scp096TargetsTracker.IsObservedBy` checks the face against."""
    model_ref = (movement or {}).get("CharacterModelTemplate")
    if not model_ref or not model_ref.get("m_PathID"):
        return None
    go = ex.pptr(fpc, model_ref).deref().read()
    model = None
    for comp in go.m_Component:
        r = comp.component.deref()
        if r.type.name == "MonoBehaviour" and ex.script_name(r).endswith("Scp096CharacterModel"):
            model = r
            break
    if model is None:
        return None
    script = ex.script_name(model)
    tree = ex.typetree(model, script) or {}
    head_ref = tree.get("<Head>k__BackingField")
    if not head_ref or not head_ref.get("m_PathID"):
        return None
    head = ex.pptr(model, head_ref).deref().read()
    root_t = _transform(go)
    if root_t is None:
        return None
    root_id = root_t.object_reader.path_id
    m = [[1, 0, 0, 0], [0, 1, 0, 0], [0, 0, 1, 0], [0, 0, 0, 1]]
    t = head
    while t is not None and t.object_reader.path_id != root_id:
        m = _mul(_trs(t), m)
        father = t.m_Father
        t = father.read() if father and father.m_PathID else None
    s = root_t.m_LocalScale
    rs = [[s.x, 0, 0, 0], [0, s.y, 0, 0], [0, 0, s.z, 0], [0, 0, 0, 1]]
    m = _mul(rs, m)
    return [m[0][3], m[1][3], m[2][3]]

def _role_type_id(ex, script: str, tree: dict) -> int:
    """FpcStandardScp serializes `_roleTypeId`; Scp079Role overrides the property, so its value
    comes from the RoleTypeId enum in the schema (member name = class name minus 'Role')."""
    if "_roleTypeId" in tree:
        return tree["_roleTypeId"]
    member = script.rsplit(".", 1)[-1].removesuffix("Role")
    # ChaosCarRole's RoleTypeId member is DrivableChaosCar, not ChaosCar.
    member = {"ChaosCar": "DrivableChaosCar"}.get(member, member)
    import json
    import os
    candidates = []
    if os.environ.get("SL_SCHEMA"):
        candidates.append(Path(os.environ["SL_SCHEMA"]))
    # The repository checkout that owns this extractor (tools/asset-extract/../../data).
    candidates.append(Path(__file__).resolve().parent.parent.parent / "data" / "schema" / "schema.json")
    for schema_path in candidates:
        if not schema_path.exists():
            continue
        schema = json.loads(schema_path.read_text(encoding="utf-8"))
        for enum in schema.get("enums", []):
            if enum["name"] == "PlayerRoles.RoleTypeId":
                for v in enum["values"]:
                    if v["name"] == member:
                        return v["value"]
    raise RuntimeError(f"RoleTypeId.{member} not found in schema.json (set SL_SCHEMA)")


def extract_roles(ex, files: list[str]) -> list[dict]:
    roles = []
    env = ex.load(*files)
    for _, obj, script in ex.monobehaviours(env, {SCRIPT_HUMAN_ROLE} | SCP_ROLE_SCRIPTS):
        tree = ex.typetree(obj, script)
        go = ex.game_object(obj)
        if tree is None or go is None:
            continue
        human = script == SCRIPT_HUMAN_ROLE
        # Scp1507Role serializes its own _team (OtherAlive / Flamingos / faction teams).
        flamingo = script == "PlayerRoles.PlayableScps.Scp1507.Scp1507Role"
        entry = {
            "role": tree["_roleId"] if human else _role_type_id(ex, script, tree),
            # Team.SCPs for FpcStandardScp; the flamingo variants carry their own team.
            # ChaosCarRole.Team is OtherAlive (6).
            "team": tree["_team"] if (human or flamingo) else (6 if script.endswith("ChaosCarRole") else 0),
            "script": script,
            "object": go.m_Name,
            "active": bool(go.m_IsActive),
            "spawnpoint_handler": _handler(ex, obj, tree.get("_spawnpointHandler")),
            "movement": _movement(ex, obj, tree.get("<FpcModule>k__BackingField")),
            "ragdoll": _ragdoll(ex, obj, tree.get("<Ragdoll>k__BackingField")),
        }
        # HumanRole._roleColor (PlayerRoleBase.RoleColor for the nickname and GetColoredName).
        if (human or flamingo) and tree.get("_roleColor") is not None:
            c = tree["_roleColor"]
            entry["role_color"] = [c["r"], c["g"], c["b"], c["a"]]
        if not human:
            # Scp079Role has no health, armor or hume shield (not an IHealthbarRole).
            if "_maxHealth" in tree:
                entry["max_health"] = tree.get("_maxHealth", 0)
            if "_armorEfficacy" in tree:
                entry["armor_efficacy"] = tree.get("_armorEfficacy")
            entry["hume_shield"] = _hume_shield(ex, obj, tree.get("<HumeShieldModule>k__BackingField"))
            # Scp953Role: damage taken while disguised (`ProcessDamageHandler`).
            if script.endswith("Scp953Role"):
                entry["disguised_damage_scale"] = tree.get("<RegularDisguisedDamageScale>k__BackingField")
                entry["round_start_disguised_damage_scale"] = tree.get(
                    "<RoundStartDisguiseDamageScale>k__BackingField"
                )
            entry["subroutines"] = _subroutines(ex, obj, tree.get("<SubroutineModule>k__BackingField"))
            fpc_ref = tree.get("<FpcModule>k__BackingField")
            if fpc_ref and fpc_ref.get("m_PathID"):
                fpc = ex.pptr(obj, fpc_ref).deref()
                fpc_tree = ex.typetree(fpc, ex.script_name(fpc)) or {}
                head = _head_point(ex, fpc, fpc_tree)
                if head is not None:
                    entry["head_point"] = head
        roles.append(entry)
    roles.sort(key=lambda r: (r["role"], r["object"]))
    return roles
