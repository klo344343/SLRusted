"""Extracts everything the facility generator needs into a single self-contained document.

Layout of mapgen.json (consumed by crates/sl-mapgen):
  pair_definitions  MapAtlasInterpreter.PairDefinitions, in order
  generators        SeedSynchronizer._zoneGenerators, in execution order; each is one of
                      kind "atlas" / "lcz" / "ez": an AtlasZoneGenerator (or subclass)
                      kind "single": a SingleRoomZoneGenerator
  rooms             every SpawnableRoom referenced by a generator (incl. holiday variants),
                    keyed by a stable id ("<file>:<path id>"), with its RoomIdentifier data

Atlas pixels are stored as hex RGBA rows in Unity's texture orientation (row 0 is the bottom),
which is what Texture2D.GetPixel(x, y) indexes.
"""

from __future__ import annotations

import math

from PIL import Image

SCRIPT_SEED_SYNCHRONIZER = "MapGeneration.SeedSynchronizer"
SCRIPT_INTERPRETER = "MapGeneration.MapAtlasInterpreter"
ROOM_IDENTIFIER_SCRIPTS = {"MapGeneration.RoomIdentifier", "MapGeneration.Rooms.MultiLevelRoomIdentifier"}
SPAWNPOINT_SCRIPTS = {
    "MapGeneration.RoomConnectors.Spawners.SimpleRoomConnectorSpawnpoint": "simple",
    "MapGeneration.RoomConnectors.Spawners.AdvancedRoomConnectorSpawnpoint": "advanced",
}
SCRIPT_STRUCTURE_SPAWNPOINT = "MapGeneration.Distributors.StructureSpawnpoint"
SCRIPT_DOOR_NAMETAG = "Interactables.Interobjects.DoorUtils.DoorNametagExtension"
SCRIPT_STRUCTURE_DISTRIBUTOR = "MapGeneration.Distributors.StructureDistributor"
ITEM_SPAWNPOINT_SCRIPTS = {
    "MapGeneration.Distributors.RandomItemSpawnpoint": "random",
    "MapGeneration.Distributors.RandomItemGroupSpawnpoint": "group",
    "MapGeneration.Distributors.PredefinedItemSpawnpoint": "predefined",
}
LOCKER_SCRIPTS = {
    "MapGeneration.Distributors.Locker",
    "MapGeneration.Distributors.PedestalScpLocker",
    "MapGeneration.Distributors.ExperimentalWeaponLocker",
    "InventorySystem.Items.MicroHID.MicroHIDPedestal",
}
CHAMBER_SCRIPTS = {
    "MapGeneration.Distributors.LockerChamber",
    "MapGeneration.Distributors.PrecisionLockerChamber",
}
# HazardSpawnpointBase subclasses (their config chance keys come from schema-extract).
HAZARD_SPAWNPOINT_SCRIPTS = {"MapGeneration.Distributors.SinkholeSpawnpoint"}
RAW_COMPONENT_SCRIPTS = set(ITEM_SPAWNPOINT_SCRIPTS) | LOCKER_SCRIPTS | CHAMBER_SCRIPTS | HAZARD_SPAWNPOINT_SCRIPTS
SCRIPT_CONNECTOR_SETTINGS = "MapGeneration.RoomConnectors.RoomConnectorDistributorSettings"
SCP079_INTERACTABLE_SCRIPTS = {
    "PlayerRoles.PlayableScps.Scp079.Cameras.Scp079Camera",
    "PlayerRoles.PlayableScps.Scp079.Scp079Speaker",
}
SCRIPT_SCP079_RECONTAINER = "PlayerRoles.PlayableScps.Scp079.Scp079Recontainer"
GENERATOR_KINDS = {
    "MapGeneration.AtlasZoneGenerator": "atlas",
    "MapGeneration.LightContainmentZoneGenerator": "lcz",
    "MapGeneration.EntranceZoneGenerator": "ez",
    "MapGeneration.SingleRoomZoneGenerator": "single",
}


def extract_mapgen(ex, scene_file: str) -> dict:
    env = ex.load(scene_file)
    wanted = {SCRIPT_SEED_SYNCHRONIZER, SCRIPT_INTERPRETER}
    found = {script: (obj, ex.typetree(obj, script)) for _, obj, script in ex.monobehaviours(env, wanted)}
    if set(found) != wanted:
        raise RuntimeError(f"map generation components missing: {wanted - set(found)}")

    interp_obj, interp = found[SCRIPT_INTERPRETER]
    pair_definitions = [
        {
            "color": _color32(p["GlyphColor"]["rgba"]),
            "center_offset": [p["GlyphCenterOffset"]["x"], p["GlyphCenterOffset"]["y"]],
            "shape": p["RoomShape"],
            "specific_rooms": list(p["SpecificRooms"]),
            "rotations": list(p["RoomRotations"]),
        }
        for p in interp["<PairDefinitions>k__BackingField"]
    ]

    sync_obj, sync = found[SCRIPT_SEED_SYNCHRONIZER]
    generator_readers = [ex.pptr(sync_obj, ref).deref() for ref in sync["_zoneGenerators"]]
    generator_index = {_key(r): i for i, r in enumerate(generator_readers)}

    rooms: dict[str, dict] = {}
    scenarios: dict[str, dict] = {}
    generators = []
    for reader in generator_readers:
        script = ex.script_name(reader)
        kind = GENERATOR_KINDS.get(script)
        if kind is None:
            raise RuntimeError(f"unknown zone generator {script}")
        tree = ex.typetree(reader, script)
        go = ex.game_object(reader)
        gen = {"kind": kind, "object": go.m_Name if go else None, "target_zone": tree["TargetZone"]}
        if kind == "single":
            pose = tree["_spawnPosition"]
            gen["room"] = _room(ex, reader, tree["Prefab"], rooms, scenarios)
            gen["position"] = _vec(pose["position"], "xyz")
            gen["rotation"] = _vec(pose["rotation"], "xyzw")
        else:
            gen["zone_height"] = tree["_zoneHeight"]
            gen["atlases"] = [_atlas(ex, reader, ref) for ref in tree["Atlases"]]
            gen["compatible_rooms"] = [_room(ex, reader, ref, rooms, scenarios) for ref in tree["CompatibleRooms"]]
            if kind == "ez":
                gen["hcz_generator"] = generator_index[_key(ex.pptr(reader, tree["_hcz"]).deref())]
                gen["hard_position_offset"] = _vec(tree["_hardPositionOffset"], "xyz")
                gen["hard_rotation_offset"] = tree["_hardRotationOffset"]
        generators.append(gen)

    return {
        "pair_definitions": pair_definitions,
        "generators": generators,
        "rooms": rooms,
        "connectors": extract_connectors(ex),
        "structures": extract_structures(ex, scene_file),
        "item_scenarios": scenarios,
    }


def _json_float(v):
    """JSON has no infinities (stepped curve tangents); write them as strings."""
    if isinstance(v, float) and math.isinf(v):
        return "Infinity" if v > 0 else "-Infinity"
    return v


def _asset_id_and_door(ex, go) -> tuple[int | None, bool]:
    """NetworkIdentity asset id of a prefab root, and whether it carries a DoorVariant."""
    asset_id, is_door = None, False
    for comp in go.m_Component:
        r = comp.component.deref()
        if r.type.name != "MonoBehaviour":
            continue
        script = ex.script_name(r)
        if script == "Mirror.NetworkIdentity":
            asset_id = ex.typetree(r, script)["_assetId"]
        elif script.startswith("Interactables.Interobjects.") and script.endswith("Door"):
            is_door = True
    return asset_id, is_door


def extract_structures(ex, scene_file: str) -> dict:
    """StructureDistributor settings: delays and the spawnable structures in settings order."""
    env = ex.load(scene_file)
    found = [(obj, ex.typetree(obj, script)) for _, obj, script in ex.monobehaviours(env, {SCRIPT_STRUCTURE_DISTRIBUTOR})]
    if len(found) != 1:
        raise RuntimeError(f"expected one StructureDistributor, found {len(found)}")
    obj, tree = found[0]
    settings_reader = ex.pptr(obj, tree["Settings"]).deref()
    settings = ex.typetree(settings_reader, ex.script_name(settings_reader))
    templates = []
    for ref in settings["SpawnableStructures"]:
        reader = ex.pptr(settings_reader, ref).deref()
        st = ex.typetree(reader, ex.script_name(reader))
        go = reader.read().m_GameObject.read()
        ex.structure_game_objects[go.m_Name] = go
        asset_id, _ = _asset_id_and_door(ex, go)
        curve = st["MinMaxProbability"]
        templates.append({
            "prefab": go.m_Name,
            "script": ex.script_name(reader),
            "asset_id": asset_id,
            "structure_type": st["StructureType"],
            "locker": _locker(ex, go) if ex.script_name(reader) in LOCKER_SCRIPTS else None,
            "curve": {
                "keys": [
                    {k: _json_float(key[k]) for k in ("time", "value", "inSlope", "outSlope", "weightedMode", "inWeight", "outWeight")}
                    for key in curve["m_Curve"]
                ],
                "pre_infinity": curve["m_PreInfinity"],
                "post_infinity": curve["m_PostInfinity"],
            },
        })
    return {
        "spawner_delay": settings["SpawnerDelay"],
        "unfreeze_delay": settings["UnfreezeDelay"],
        "templates": templates,
    }


def extract_connectors(ex) -> list[dict]:
    """RoomConnectorDistributorSettings.RegisteredConnectors, in registration order."""
    env = ex.load("resources.assets")
    found = [(obj, ex.typetree(obj, script)) for _, obj, script in ex.monobehaviours(env, {SCRIPT_CONNECTOR_SETTINGS})]
    if len(found) != 1:
        # Resources.LoadAll order would matter with several presets; not needed for 14.2.9.
        raise RuntimeError(f"expected one connector settings preset, found {len(found)}")
    settings_obj, settings = found[0]
    result, seen = [], set()
    for ref in settings["SpawnableConnectors"]:
        reader = ex.pptr(settings_obj, ref).deref()
        if _key(reader) in seen:
            continue
        seen.add(_key(reader))
        tree = ex.typetree(reader, ex.script_name(reader))
        go = reader.read().m_GameObject.read()
        asset_id, is_door = _asset_id_and_door(ex, go)
        ex.connector_game_objects[go.m_Name] = go
        data = tree["SpawnData"]
        result.append({
            "prefab": go.m_Name,
            "script": ex.script_name(reader),
            "asset_id": asset_id,
            "is_door": is_door,
            "type": data["ConnectorType"],
            "min_instances": data["MinInstances"],
            "max_instances": data["MaxInstances"],
            "min_percent": data["MinPercent"],
            "max_percent": data["MaxPercent"],
        })
    return result


def _key(reader) -> str:
    return f"{reader.assets_file.name}:{reader.path_id}"


def _vec(v: dict, axes: str) -> list[float]:
    return [v[a] for a in axes]


def _color32(rgba: int) -> list[int]:
    # Color32 is serialized as a packed uint with r in the lowest byte.
    return [(rgba >> shift) & 0xFF for shift in (0, 8, 16, 24)]


def _atlas(ex, owner, ref: dict) -> dict:
    tex = ex.pptr(owner, ref).read()
    image = tex.image.convert("RGBA").transpose(Image.FLIP_TOP_BOTTOM)  # back to Unity orientation
    width, height = image.size
    raw = image.tobytes()
    rows = [raw[y * width * 4:(y + 1) * width * 4].hex() for y in range(height)]
    return {"name": tex.m_Name, "width": width, "height": height, "rows": rows}


def _room(ex, owner, ref: dict, rooms: dict[str, dict], scenarios: dict[str, dict]) -> str:
    """Registers the referenced SpawnableRoom (and its holiday variants) and returns its id."""
    reader = ex.pptr(owner, ref).deref()
    key = _key(reader)
    if key in rooms:
        return key
    tree = ex.typetree(reader, "MapGeneration.SpawnableRoom")
    go = reader.read().m_GameObject.read()
    identifier = None
    for comp in go.m_Component:
        comp_reader = comp.component.read().object_reader
        if comp_reader.type.name == "MonoBehaviour" and ex.script_name(comp_reader) in ROOM_IDENTIFIER_SCRIPTS:
            identifier = ex.typetree(comp_reader, ex.script_name(comp_reader))
            break
    if identifier is None:
        seen = [(c.component.read().object_reader.type.name,
                 ex.script_name(c.component.read().object_reader)) for c in go.m_Component]
        raise RuntimeError(f"room {go.m_Name} has no RoomIdentifier; components: {seen}")

    h = _hierarchy(ex, go)
    ex.room_game_objects[key] = go
    rooms[key] = {}  # reserve before recursing into variants
    variants = [
        {"holiday": v["<Holiday>k__BackingField"], "room": _room(ex, reader, v["<Result>k__BackingField"], rooms, scenarios)}
        for v in tree.get("HolidayVariants", [])
        if v["<Result>k__BackingField"]["m_PathID"] != 0
    ]
    rooms[key] = {
        "prefab": go.m_Name,
        "name": identifier["Name"],
        "shape": identifier["Shape"],
        "zone": identifier["Zone"],
        "min_amount": tree["MinAmount"],
        "max_amount": tree["MaxAmount"],
        "chance_multiplier": tree["ChanceMultiplier"],
        "adjacent_chance_multiplier": tree["AdjacentChanceMultiplier"],
        "first_chance_multiplier": tree["FirstChanceMultiplier"],
        "special_room": bool(tree["SpecialRoom"]),
        "holiday_variants": variants,
        "renderer_bounds": h["renderer_bounds"],
        "scp079_interactables": h["scp079_interactables"],
        "scp079_cameras": h["scp079_cameras"],
        "scp079_speakers": h["scp079_speakers"],
        "scp079_recontainer": h["scp079_recontainer"],
        "identities": h["identities"],
        "connector_spawnpoints": h["connector_spawnpoints"],
        "structure_spawnpoints": h["structure_spawnpoints"],
        "door_nametags": h["door_nametags"],
        "item_spawnpoints": [
            _item_spawnpoint(ex, c, h["transforms"], scenarios)
            for c in h["components"] if c["script"] in ITEM_SPAWNPOINT_SCRIPTS
        ],
        "hazard_spawnpoints": [
            _hazard_spawnpoint(ex, c) for c in h["components"] if c["script"] in HAZARD_SPAWNPOINT_SCRIPTS
        ],
        "lockers": [
            {"path": c["path"], "active": c["active"], "local_position": c["local_position"],
             "local_rotation": c["local_rotation"], "locker": _locker_data(h, c, ex)}
            for c in h["components"] if c["script"] in LOCKER_SCRIPTS
        ],
    }
    return key


def _hierarchy(ex, root_go) -> dict:
    """Walks a prefab: NetworkIdentities, room connector and structure spawnpoints, door nametags,
    every Transform (by path id, to resolve references) and the raw components of the scripts in
    RAW_COMPONENT_SCRIPTS.

    The walk is a depth-first pre-order over the hierarchy (a GameObject's own components first,
    then its children in sibling order), which is the order of GetComponentsInChildren and the
    order Instantiate wakes components up in. Positions and rotations are relative to the room
    root, whose own position and rotation are replaced by Instantiate while its scale is kept.
    """
    identities, spawnpoints, structure_spawnpoints, nametags = [], [], [], []
    transforms, components = {}, []
    renderer_bounds, mesh_bounds = [], {}
    scp079_interactables = 0
    scp079_cameras, scp079_speakers = [], []
    scp079_recontainer = None

    def walk(go, path: str, matrix, rotation, active: bool, blocked_above: bool = False, canvas: bool = False):
        nonlocal scp079_interactables, scp079_recontainer
        active = active and bool(go.m_IsActive)
        # StaticBaker: the outermost object with an Animator, AutoMoveAndRotate or an
        # IBlockStaticBatching component (outside canvases) is moved out of the room, keeping
        # its world pose.
        blocking = False
        has_renderer = False
        mesh_filter = None
        for comp in go.m_Component:
            reader = comp.component.deref()
            kind = reader.type.name
            if kind == "Canvas":
                canvas = True
            elif kind == "Animator":
                blocking = True
            elif kind == "MeshRenderer":
                has_renderer = True
            elif kind == "MeshFilter":
                mesh_filter = reader
            elif kind == "MonoBehaviour" and ex.script_name(reader) in ex.static_blockers:
                blocking = True
        extracted = blocking and not blocked_above and not canvas
        # RoomIdentifier resets the world bounds of each active child MeshRenderer.
        # Preserve the transformed half-axes so the room's world rotation can be applied
        # before taking the renderer's axis-aligned bounds.
        if active and has_renderer and mesh_filter is not None:
            mesh_ptr = mesh_filter.read().m_Mesh
            if mesh_ptr:
                mesh = mesh_ptr.deref()
                key = _key(mesh)
                if key not in mesh_bounds:
                    mesh_bounds[key] = mesh.read().m_LocalAABB
                box = mesh_bounds[key]
                center = [box.m_Center.x, box.m_Center.y, box.m_Center.z]
                extent = [box.m_Extent.x, box.m_Extent.y, box.m_Extent.z]
                renderer_bounds.append([
                    [sum(row[i] * center[i] for i in range(3)) + row[3] for row in matrix[:3]],
                    *[[matrix[i][axis] * extent[axis] for i in range(3)] for axis in range(3)],
                ])
        transform = None
        for comp in go.m_Component:
            reader = comp.component.deref()
            kind = reader.type.name
            if kind in ("Transform", "RectTransform"):
                if transform is None:
                    transform = reader.read()
                    transforms[reader.path_id] = {
                        "path": path,
                        "local_position": [matrix[0][3], matrix[1][3], matrix[2][3]],
                        "local_rotation": rotation,
                    }
                continue
            if kind != "MonoBehaviour":
                continue
            script = ex.script_name(reader)
            local_position = [matrix[0][3], matrix[1][3], matrix[2][3]]
            if script in SCP079_INTERACTABLE_SCRIPTS and active:
                scp079_interactables += 1
                entry = _scp079_interactable(ex, reader, script, path, local_position, rotation)
                if entry is not None:
                    (scp079_cameras if script.endswith("Scp079Camera") else scp079_speakers).append(entry)
            elif script == SCRIPT_SCP079_RECONTAINER and active:
                scp079_recontainer = _recontainer(ex, reader, path)
            elif script == "Mirror.NetworkIdentity":
                # StaticBaker reparents extracted objects to a scale-1 root keeping their world
                # pose, so their spawn localScale is the accumulated (lossy) scale, not their own.
                identities.append({"path": path, "source_key": _key(reader), "object": go.m_Name, "local_position": local_position,
                                   "local_rotation": rotation, "local_scale": _matrix_scale(matrix),
                                   "active_self": bool(go.m_IsActive),
                                   "active": active, "extracted": extracted})
            elif script in SPAWNPOINT_SCRIPTS:
                tree = ex.typetree(reader, script)
                spawnpoint = {
                    "kind": SPAWNPOINT_SCRIPTS[script],
                    "path": path,
                    "active": active,
                    "local_position": local_position,
                    "local_rotation": rotation,
                    "desired_nametag": tree["DesiredNametag"],
                    "connector_priority": tree["ConnectorPriority"],
                    "spawn_priority": tree["SpawnPriority"],
                    "fallback_type": tree["_fallbackType"],
                }
                if spawnpoint["kind"] == "simple":
                    spawnpoint["types"] = list(tree["RoomConnectorTypes"])
                else:
                    spawnpoint["connectors"] = [
                        {"chance": c["Chance"], "types": list(c["RoomConnectorTypes"])} for c in tree["Connectors"]
                    ]
                spawnpoints.append(spawnpoint)
            elif script == SCRIPT_STRUCTURE_SPAWNPOINT:
                tree = ex.typetree(reader, script)
                structure_spawnpoints.append({
                    "path": path,
                    "active": active,
                    "local_position": local_position,
                    "local_rotation": rotation,
                    "compatible": list(tree["CompatibleStructures"]),
                    "trigger_door_name": tree["TriggerDoorName"],
                })
            elif script == SCRIPT_DOOR_NAMETAG:
                tree = ex.typetree(reader, script)
                nametags.append({"path": path, "active": active, "nametag": tree["_nametag"]})
            elif script in RAW_COMPONENT_SCRIPTS:
                components.append({
                    "script": script, "reader": reader, "path": path, "active": active,
                    "tree": ex.typetree(reader, script),
                    "local_position": local_position, "local_rotation": rotation,
                })
        if transform is None:
            return
        for child_ptr in transform.m_Children:
            child = child_ptr.read()
            child_go = child.m_GameObject.read()
            q = child.m_LocalRotation
            walk(child_go, f"{path}/{child_go.m_Name}", _mul(matrix, _trs(child)),
                 _qmul(rotation, [q.x, q.y, q.z, q.w]), active, blocked_above or blocking, canvas)

    root_transform = next(
        c.component.read() for c in root_go.m_Component if c.component.deref().type.name in ("Transform", "RectTransform")
    )
    s = root_transform.m_LocalScale
    walk(root_go, root_go.m_Name, [[s.x, 0, 0, 0], [0, s.y, 0, 0], [0, 0, s.z, 0], [0, 0, 0, 1]],
         [0.0, 0.0, 0.0, 1.0], True)
    return {
        "renderer_bounds": renderer_bounds,
        "identities": identities,
        "connector_spawnpoints": spawnpoints,
        "structure_spawnpoints": structure_spawnpoints,
        "door_nametags": nametags,
        "transforms": transforms,
        "components": components,
        "scp079_interactables": scp079_interactables,
        "scp079_cameras": scp079_cameras,
        "scp079_speakers": scp079_speakers,
        "scp079_recontainer": scp079_recontainer,
    }


def _recontainer(ex, reader, path: str) -> dict | None:
    """`Scp079Recontainer` (HCZ_079): the containment gates and activator glass by their
    hierarchy paths in the room, the overcharge duration and the CASSIE lines."""
    tree = ex.typetree(reader, SCRIPT_SCP079_RECONTAINER)
    if tree is None:
        return None

    def component_path(ref):
        if not ref or not ref.get("m_PathID") or ref.get("m_FileID"):
            return None
        try:
            go = ex.pptr(reader, ref).deref().read().m_GameObject.read()
        except Exception:  # noqa: BLE001
            return None
        names = [go.m_Name]
        t = None
        for comp in go.m_Component:
            r = comp.component.deref()
            if r.type.name in ("Transform", "RectTransform"):
                t = r.read()
                break
        while t is not None and t.m_Father and t.m_Father.m_PathID:
            t = t.m_Father.read()
            names.append(t.m_GameObject.read().m_Name)
        return "/".join(reversed(names))

    return {
        "path": path,
        "containment_gates": [p for p in (component_path(r) for r in tree.get("_containmentGates") or []) if p],
        "activator_glass": component_path(tree.get("_activatorGlass")),
        "lockdown_duration": tree.get("_lockdownDuration", 0.0),
        "announcement_progress": tree.get("_announcementProgress", ""),
        "announcement_all_activated": tree.get("_announcementAllActivated", ""),
        "announcement_countdown": tree.get("_announcementCountdown", ""),
        "announcement_success": tree.get("_announcementSuccess", ""),
        "announcement_failure": tree.get("_announcementFailure", ""),
    }


def _scp079_interactable(ex, reader, script: str, path: str, position, rotation) -> dict | None:
    """A facility camera or speaker (`Scp079InteractableBase`): its pose relative to the room
    root and, for cameras, the label, IsMain and the axis constraints with the pivot's initial
    local rotation (the axis target starts there, normalized into the constraint range)."""
    tree = ex.typetree(reader, script)
    if tree is None:
        return None
    entry = {"path": path, "local_position": position, "local_rotation": rotation}
    if not script.endswith("Scp079Camera"):
        return entry
    entry["label"] = tree.get("Label", "")
    entry["is_main"] = bool(tree.get("IsMain"))
    for axis, name in (("VerticalAxis", "vertical"), ("HorizontalAxis", "horizontal"), ("ZoomAxis", "zoom")):
        a = tree.get(axis) or {}
        c = a.get("_constraints") or {"x": 0.0, "y": 0.0}
        entry[name] = {"min": c["x"], "max": c["y"]}
        pivot = a.get("_pivot") or a.get("_zoomBone")
        if pivot and pivot.get("m_PathID") and pivot.get("m_FileID") == 0:
            try:
                t = ex.pptr(reader, pivot).read()
                q = t.m_LocalRotation
                entry[name]["pivot_rotation"] = [q.x, q.y, q.z, q.w]
            except Exception:  # noqa: BLE001 - unresolved pivots keep the identity rotation
                pass
    return entry


def _hazard_spawnpoint(ex, component: dict) -> dict:
    """A HazardSpawnpointBase: the hazard prefab it spawns, with which scale."""
    tree = component["tree"]
    reader = ex.pptr(component["reader"], tree["HazardPrefab"]).deref()
    go = reader.read().m_GameObject.read()
    asset_id, _ = _asset_id_and_door(ex, go)
    scale = tree["SpawnScale"]
    return {
        "script": component["script"],
        "path": component["path"],
        "active": component["active"],
        "local_position": component["local_position"],
        "local_rotation": component["local_rotation"],
        "hazard_prefab": go.m_Name,
        "hazard_script": ex.script_name(reader),
        "asset_id": asset_id,
        "scale": [scale["x"], scale["y"], scale["z"]],
    }


def _transform_ref(transforms: dict, ref: dict | None) -> dict | None:
    """A Transform referenced from within the same prefab, as {path, local_position, local_rotation}."""
    if not ref or ref["m_PathID"] == 0 or ref["m_FileID"] != 0:
        return None
    return transforms.get(ref["m_PathID"])


def _item_spawnpoint(ex, component: dict, transforms: dict, scenarios: dict) -> dict:
    tree, kind = component["tree"], ITEM_SPAWNPOINT_SCRIPTS[component["script"]]
    result = {
        "kind": kind,
        "path": component["path"],
        "active": component["active"],
        "trigger_door_name": tree["TriggerDoorName"],
        "spawn_empty_chance": tree["SpawnEmptyChance"],
        "max_uses": tree["MaxUses"],
        "scenario": None,
    }
    if kind == "random":
        result["presets"] = [
            {"item": p["TargetItem"], "chance": p["Chance"],
             "positions": [_transform_ref(transforms, t) for t in p["PossibleSpawnpoints"]]}
            for p in tree["Presets"]
        ]
    elif kind == "group":
        result["groups"] = [
            {"chance": g["Chance"],
             "items": [{"item": i["TargetItem"], "position": _transform_ref(transforms, i["Position"])}
                       for i in g["Items"]]}
            for g in tree["Presets"]
        ]
    else:
        result["item"] = tree["TargetItem"]
        result["positions"] = [_transform_ref(transforms, t) for t in tree["PossibleSpawnpoints"]]
    scenario_ref = tree.get("Scenario")
    if scenario_ref and scenario_ref["m_PathID"] != 0:
        reader = ex.pptr(component["reader"], scenario_ref).deref()
        key = _key(reader)
        if key not in scenarios:
            st = ex.typetree(reader, ex.script_name(reader))
            scenarios[key] = {
                "name": st["m_Name"],
                "min_selections": st["MinSelections"],
                "max_selections": st["MaxSelections"],
                "blacklisted_attachments": list(st["BlacklistedAttachments"]),
            }
        result["scenario"] = key
    return result


def _locker(ex, root_go) -> dict:
    """Locker data of a structure prefab (the locker is the prefab root)."""
    h = _hierarchy(ex, root_go)
    lockers = [c for c in h["components"] if c["script"] in LOCKER_SCRIPTS]
    if len(lockers) != 1:
        raise RuntimeError(f"{root_go.m_Name}: expected one locker component, found {len(lockers)}")
    return _locker_data(h, lockers[0], ex)


def _relative_to(base: dict, t: dict | None) -> dict | None:
    """`t` (relative to the prefab root) expressed relative to `base` (also relative to the root)."""
    if t is None:
        return None
    inv = _qconj(base["local_rotation"])
    delta = [a - b for a, b in zip(t["local_position"], base["local_position"])]
    return {
        "path": t["path"],
        "local_position": _qrotate(inv, delta),
        "local_rotation": _qmul(inv, t["local_rotation"]),
    }


def _component_path(ex, h: dict, owner, ref: dict | None) -> str | None:
    """The hierarchy path of the GameObject of a component referenced within the same prefab."""
    if not ref or ref["m_PathID"] == 0 or ref["m_FileID"] != 0:
        return None
    go = ex.pptr(owner, ref).deref().read().m_GameObject.deref().read()
    transform = go.m_Component[0].component.path_id
    t = h["transforms"].get(transform)
    return t["path"] if t else None


def _locker_data(h: dict, component: dict, ex=None) -> dict:
    """Loot table, chamber limits and chambers of a locker component; chamber transforms are
    relative to the locker's GameObject."""
    locker = component["tree"]
    rel = lambda t: _relative_to(component, t)  # noqa: E731
    chambers_by_id = {c["reader"].path_id: c for c in h["components"] if c["script"] in CHAMBER_SCRIPTS}
    chambers = []
    for ref in locker["Chambers"]:
        c = chambers_by_id[ref["m_PathID"]]
        t = c["tree"]
        chambers.append({
            "script": c["script"],
            "path": c["path"],
            "acceptable_items": list(t["AcceptableItems"]),
            "required_permissions": t["RequiredPermissions"],
            "spawn_on_first_opening": bool(t["SpawnOnFirstChamberOpening"]),
            # Without an animator the chamber counts as open from the start: its content is
            # unlocked and spawned immediately (LockerChamber.AnimatorSet / OnFirstTimeOpen).
            "has_animator": t["_animator"]["m_PathID"] != 0,
            "use_multiple_spawnpoints": bool(t["_useMultipleSpawnpoints"]),
            # The door animation: the chamber cannot be toggled again before it ends.
            "animation_time": t.get("_animationTime", 1.0),
            "spawnpoint": rel(_transform_ref(h["transforms"], t["Spawnpoint"])),
            "spawnpoints": [rel(_transform_ref(h["transforms"], r)) for r in t["_spawnpoints"]],
            "spawnpoint_overrides": [
                {"items": list(o["AcceptedItemTypes"]),
                 "spawnpoint": rel(_transform_ref(h["transforms"], o["Spawnpoint"]))}
                for o in t.get("_spawnpointOverrides", [])
            ],
        })
    return {
        "script": component["script"],
        "loot": [
            {"item": loot["TargetItem"], "remaining_uses": loot["RemainingUses"],
             "max_per_chamber": loot["MaxPerChamber"], "probability_points": loot["ProbabilityPoints"],
             "min_per_chamber": loot["MinPerChamber"]}
            for loot in locker["Loot"]
        ],
        "min_chambers_to_fill": locker["MinChambersToFill"],
        "max_chambers_to_fill": locker["MaxChambersToFill"],
        "global_limits": [{"item": g["ItemType"], "limit": g["Limit"]} for g in locker.get("_globalLimits", [])],
        "chambers": chambers,
        # MicroHIDPedestal._hidDoor: the Micro-HID stays locked until this door opens.
        "hid_door": _component_path(ex, h, component["reader"], locker.get("_hidDoor")) if ex else None,
    }


def _qconj(q) -> list[float]:
    return [-q[0], -q[1], -q[2], q[3]]


def _qrotate(q, v) -> list[float]:
    u, w = q[:3], q[3]
    cross = lambda a, b: [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]  # noqa: E731
    t = [2 * c for c in cross(u, v)]
    ut = cross(u, t)
    return [v[i] + w * t[i] + ut[i] for i in range(3)]


def _qmul(a, b) -> list[float]:
    ax, ay, az, aw = a
    bx, by, bz, bw = b
    return [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]


def _trs(t) -> list[list[float]]:
    """Local transform matrix of a Transform (Unity applies scale, then rotation, then translation)."""
    p, q, s = t.m_LocalPosition, t.m_LocalRotation, t.m_LocalScale
    x, y, z, w = q.x, q.y, q.z, q.w
    r = [
        [1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w)],
        [2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w)],
        [2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)],
    ]
    scale = (s.x, s.y, s.z)
    m = [[r[i][j] * scale[j] for j in range(3)] + [(p.x, p.y, p.z)[i]] for i in range(3)]
    m.append([0.0, 0.0, 0.0, 1.0])
    return m


def _mul(a, b):
    return [[sum(a[i][k] * b[k][j] for k in range(4)) for j in range(4)] for i in range(4)]


def _matrix_scale(matrix) -> list[float]:
    """Length of each column of the linear part: the accumulated scale along the local axes."""
    return [math.sqrt(sum(matrix[r][c] ** 2 for r in range(3))) for c in range(3)]
