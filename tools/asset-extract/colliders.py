"""Collision geometry of the facility: the colliders of every room prefab and room connector.

Writes colliders.json:
  layers            the 32 physics layer names (TagManager)
  collision_matrix  per layer, the bit mask of the layers it collides with (DynamicsManager)
  meshes            MeshCollider meshes, each once: vertices (float32 x, y, z) and triangle
                    indices (uint32), base64 little-endian
  terrains          TerrainCollider heightmaps: resolution, scale and heights (int16, base64)
  prefabs           by "room:<mapgen room key>", "connector:<prefab name>", "structure:<prefab
                    name>" (the structure distributor's spawnables) and "elevator:<prefab name>"
                    (elevator chambers): the colliders of the prefab, in prefab root space

A collider has its layer, whether it is a trigger (Unity's queries hit triggers by default), the
matrix from its GameObject to the prefab root (3x4, rows), its shape, and the path and source key
of the closest NetworkIdentity above it (doors move their panels by door state).
`animated: "chopper"` marks the OH-58D capsules: their parent is animated by `chopper.json`, so
they must not be baked into the room's static geometry.
Only colliders that are enabled and active in the hierarchy are kept.
"""

from __future__ import annotations

import base64
import json
import struct

import UnityPy
from UnityPy.helpers.MeshHelper import MeshHandler

from items import item_prefabs, _has_pptr
from mapgen import _key, _mul, _trs

SHAPES = {"BoxCollider", "SphereCollider", "CapsuleCollider", "MeshCollider", "TerrainCollider"}

SCRIPT_CLUTTER_SPAWNER = "ClutterSpawner"
SCRIPT_CLUTTER = "Clutter"


def _holiday_values(ex) -> set:
    """Non-None `MapGeneration.Holidays.HolidayType` values, from the schema."""
    # data_dir is <install>/SCPSL_Data; the extracted schema lives in <repo>/data/schema.
    schema_path = ex.data_dir.parent.parent / "data" / "schema" / "schema.json"
    try:
        schema = json.loads(schema_path.read_text(encoding="utf-8"))
        for enum in schema.get("enums", []):
            if enum["name"] == "MapGeneration.Holidays.HolidayType":
                return {v["value"] for v in enum["values"] if v["name"] != "None"}
    except Exception:  # noqa: BLE001 - fall back to the shipped 14.2.9 values
        pass
    return {1, 2, 3}


def _go_key(go) -> tuple:
    return go.assets_file.name, go.object_reader.path_id


def _transform_of(go):
    for comp in go.m_Component:
        reader = comp.component.deref()
        if reader.type.name in ("Transform", "RectTransform"):
            return reader.read()
    return None


def seasonal_clutter_holders(ex, root_go, holiday_values: set) -> set:
    """Keys of the GameObjects whose subtree `ClutterSpawner` destroys on a normal (no-holiday) map.

    `ClutterSpawner.GenerateClutter` destroys `Clutter.holderObject` whenever the entry's holiday
    condition fails. With `HolidayType.None` every seasonal entry (`targetHolidays` non-empty) fails
    and no replacement spawns, so the holder subtree's colliders must not exist. An entry with empty
    `targetHolidays` always spawns a replacement (`IsAnyHolidayActive(empty)` is true), so a holder
    referenced by any such entry keeps its colliders.
    """
    clutter_components: dict[int, dict] = {}
    spawners: list[dict] = []

    def collect(go):
        for comp in go.m_Component:
            reader = comp.component.deref()
            if reader.type.name != "MonoBehaviour":
                continue
            script = ex.script_name(reader)
            if script == SCRIPT_CLUTTER:
                clutter_components[reader.path_id] = reader
            elif script == SCRIPT_CLUTTER_SPAWNER:
                tree = ex.typetree(reader, script)
                if tree is not None:
                    spawners.append(tree)
        transform = _transform_of(go)
        if transform is None:
            return
        for child_ptr in transform.m_Children:
            collect(child_ptr.read().m_GameObject.read())

    collect(root_go)
    if not spawners:
        return set()

    # Holder GameObject key per Clutter component (holderObject, defaulting to the component's own GO).
    holder_key: dict[int, tuple] = {}
    for path_id, reader in clutter_components.items():
        tree = ex.typetree(reader, SCRIPT_CLUTTER)
        if tree is None:
            continue
        ref = tree.get("holderObject")
        holder_go = None
        if ref and ref.get("m_PathID"):
            try:
                holder_go = ex.pptr(reader, ref).deref().read()
            except Exception:  # noqa: BLE001
                holder_go = None
        if holder_go is None:
            holder_go = reader.read().m_GameObject.read()
        holder_key[path_id] = _go_key(holder_go)

    # A holder keeps its colliders when some entry spawns a replacement on a normal map.
    # GenerateClutter: flag3 = targetHolidays.IsAnyHolidayActive() (true for an empty list);
    # spawn = invertTimespan ? !flag3 : flag3. With no holiday active, flag3 is true only for an
    # empty list, so a non-inverted empty-holidays entry always spawns, and an inverted entry
    # listing every holiday never matches and also always spawns.
    keeps: set[tuple] = set()
    seasonal: set[tuple] = set()
    for tree in spawners:
        for entry in tree.get("clutters", []):
            ref = entry.get("clutterComponent")
            if not ref or not ref.get("m_PathID"):
                continue
            key = holder_key.get(ref["m_PathID"])
            if key is None:
                continue
            holidays = set(entry.get("targetHolidays") or [])
            invert = bool(entry.get("invertTimespan"))
            spawns_without_holiday = (not holidays) if not invert else holidays >= holiday_values
            if spawns_without_holiday:
                keeps.add(key)
            else:
                seasonal.add(key)
    return seasonal - keeps


def _b64(fmt: str, values) -> str:
    return base64.b64encode(struct.pack(f"<{len(values)}{fmt}", *values)).decode("ascii")


class _Collector:
    def __init__(self, ex):
        self.ex = ex
        self.meshes: list[dict] = []
        self.mesh_index: dict[tuple[str, int], int] = {}
        self.terrains: list[dict] = []
        self.materials: dict[tuple[str, int], dict] = {}
        self.failures = 0

    def material(self, collider):
        ref = collider.m_Material
        if ref is None or not ref.m_PathID:
            return None
        reader = ref.deref()
        key = reader.assets_file.name, reader.path_id
        if key not in self.materials:
            data = reader.read_typetree()
            self.materials[key] = {
                "friction": data["m_DynamicFriction"],
                "static_friction": data["m_StaticFriction"],
                "restitution": data["m_Bounciness"],
                "friction_combine": data["m_FrictionCombine"],
                "restitution_combine": data["m_BounceCombine"],
            }
        return self.materials[key]

    def mesh(self, collider, probuilder=None) -> int | None:
        ref = collider.m_Mesh
        if ref is None or not ref.m_PathID:
            # ProBuilder keeps the collision mesh on the ProBuilderMesh component (m_Mesh is null
            # in the build); reconstruct it from its positions and face indexes.
            if probuilder is not None:
                return self.probuilder_mesh(probuilder)
            return None
        try:
            reader = ref.deref()
        except Exception:  # noqa: BLE001
            self.failures += 1
            return None
        key = (reader.assets_file.name, reader.path_id)
        if key not in self.mesh_index:
            try:
                h = MeshHandler(reader.read())
                h.process()
                vertices = [c for v in h.m_Vertices for c in v[:3]]
                indices = [i for group in h.get_triangles() for tri in group for i in tri]
            except Exception:  # noqa: BLE001 - unreadable meshes are reported, not fatal
                self.failures += 1
                return None
            self.mesh_index[key] = len(self.meshes)
            self.meshes.append({"vertices": _b64("f", vertices), "indices": _b64("I", indices)})
        return self.mesh_index[key]

    def probuilder_mesh(self, reader) -> int | None:
        """`ProBuilderMesh.ToMesh`: the faces' indexes into the shared position list."""
        key = (reader.assets_file.name, reader.path_id)
        if key in self.mesh_index:
            return self.mesh_index[key]
        tree = self.ex.typetree(reader, self.ex.script_name(reader))
        if tree is None:
            self.failures += 1
            return None
        try:
            vertices = [c for p in tree["m_Positions"] for c in (p["x"], p["y"], p["z"])]
            indices = [i for face in tree["m_Faces"] for i in face["m_Indexes"]]
        except Exception:  # noqa: BLE001
            self.failures += 1
            return None
        if not vertices or not indices:
            return None
        self.mesh_index[key] = len(self.meshes)
        self.meshes.append({"vertices": _b64("f", vertices), "indices": _b64("I", indices)})
        return self.mesh_index[key]

    def terrain(self, collider) -> int | None:
        try:
            data = collider.m_TerrainData.read()
        except Exception:  # noqa: BLE001
            self.failures += 1
            return None
        hm = data.m_Heightmap
        s = hm.m_Scale
        self.terrains.append({
            "resolution": hm.m_Resolution,
            "scale": [s.x, s.y, s.z],
            "heights": _b64("h", list(hm.m_Heights)),
        })
        return len(self.terrains) - 1

    def prefab(self, root_go, enabled_colliders=(), attachments=None, excluded=(), forced=None) -> list[dict]:
        out = []
        inactive_out = []
        attachments = attachments or {}
        excluded = set(excluded)
        forced = forced or {}

        def walk(go, key, path: str, matrix, active: bool, identity: tuple[str, str] | None, conditions=(), force_tag=None, inactive: bool = False):
            if key in excluded:
                return
            mask = attachments.get(key)
            if mask is not None:
                conditions = (*conditions, mask)
            if key in forced:
                force_tag = forced[key]
            inactive = inactive or not bool(go.m_IsActive)
            if mask is not None or force_tag is not None:
                inactive = False
            active = active and (mask is not None or force_tag is not None or bool(go.m_IsActive))
            transform = None
            probuilder = None
            pit_killer = False
            for comp in go.m_Component:
                reader = comp.component.deref()
                kind = reader.type.name
                if kind in ("Transform", "RectTransform"):
                    transform = transform or reader.read()
                elif kind == "MonoBehaviour":
                    script = self.ex.script_name(reader)
                    if script == "Mirror.NetworkIdentity":
                        identity = (path, _key(reader))
                    elif script == "UnityEngine.ProBuilder.ProBuilderMesh":
                        probuilder = reader
                    elif script == "PitKiller" and reader.get_raw_data()[12]:
                        pit_killer = True
            for comp in go.m_Component:
                reader = comp.component.deref()
                kind = reader.type.name
                if kind not in SHAPES or (not active and not inactive):
                    continue
                c = reader.read()
                if not getattr(c, "m_Enabled", True) and (reader.assets_file.name, reader.path_id) not in enabled_colliders:
                    continue
                entry = {
                    "layer": go.m_Layer,
                    "trigger": bool(getattr(c, "m_IsTrigger", False)),
                    "matrix": [x for row in matrix[:3] for x in row],
                    "identity": identity[0] if identity else None,
                    "path": path,
                }
                if identity is not None:
                    entry["identity_source"] = identity[1]
                # The Chaos vehicle's trigger moves with CIVanArrive. The server does not
                # simulate that animator, so its authored pose must never become a static kill zone.
                if pit_killer and entry["trigger"] and "/CIVanArrive/" not in path:
                    entry["pit_killer"] = True
                # The OH-58D Animator drives this node's parent and switches the node off in
                # `Startup.anim`; see chopper.py. They are registered as a moving body instead of
                # being baked into the room's static geometry.
                if "/Chopper/OH-58D/Colliders/" in path:
                    entry["animated"] = "chopper"
                material = self.material(c)
                if material is not None:
                    entry["material"] = material
                if conditions:
                    entry["attachments"] = conditions
                if force_tag is not None:
                    entry["wall_panel"] = force_tag
                if kind == "BoxCollider":
                    entry.update(shape="box", center=_v(c.m_Center), size=_v(c.m_Size))
                elif kind == "SphereCollider":
                    entry.update(shape="sphere", center=_v(c.m_Center), radius=c.m_Radius)
                elif kind == "CapsuleCollider":
                    entry.update(shape="capsule", center=_v(c.m_Center), radius=c.m_Radius,
                                 height=c.m_Height, direction=c.m_Direction)
                elif kind == "MeshCollider":
                    mesh = self.mesh(c, probuilder)
                    if mesh is None:
                        continue
                    entry.update(shape="mesh", mesh=mesh, convex=bool(c.m_Convex))
                else:
                    terrain = self.terrain(c)
                    if terrain is None:
                        continue
                    entry.update(shape="terrain", terrain=terrain)
                (inactive_out if inactive else out).append(entry)
            if transform is None:
                return
            for child_ptr in transform.m_Children:
                child = child_ptr.read()
                child_go = child.m_GameObject.read()
                key = child.m_GameObject.deref()
                walk(child_go, (key.assets_file.name, key.path_id), f"{path}/{child_go.m_Name}",
                     _mul(matrix, _trs(child)), active, identity, conditions, force_tag, inactive)

        root_transform = next(
            c.component.read() for c in root_go.m_Component
            if c.component.deref().type.name in ("Transform", "RectTransform")
        )
        s = root_transform.m_LocalScale
        root = root_transform.m_GameObject.deref()
        walk(root_go, (root.assets_file.name, root.path_id), root_go.m_Name,
             [[s.x, 0, 0, 0], [0, s.y, 0, 0], [0, 0, s.z, 0], [0, 0, 0, 1]], True, None)
        # Some room variants carry a static duplicate of an animator-driven leaf under the
        # frame while the animated group itself is authored inactive (HCZ_096's left door
        # leaf): the colliders are identical, so keep the animated copy's path (which the
        # door panels match) and drop the inactive duplicate.
        def _dedupe_key(e):
            def rounded(values, digits=4):
                return tuple(round(float(x), digits) for x in values) if values is not None else None
            return (
                e.get("shape"), e["layer"], e["trigger"],
                # The two copies accumulate their world matrix through different
                # hierarchies; agree to 3 decimals, not bit-exactly.
                rounded(e["matrix"], 3), rounded(e.get("center")), rounded(e.get("size")),
                e.get("mesh"), e.get("radius"), e.get("convex"),
            )

        active_index = {}
        for i, e in enumerate(out):
            active_index.setdefault(_dedupe_key(e), []).append(i)
        for e in inactive_out:
            idxs = active_index.get(_dedupe_key(e))
            if not idxs:
                continue
            twin = out[idxs.pop(0)]
            twin["path"] = e["path"]
            if "identity" in e:
                twin["identity"] = e["identity"]
            if "identity_source" in e:
                twin["identity_source"] = e["identity_source"]
        return out


def _v(v) -> list[float]:
    return [v.x, v.y, v.z]


def _physics_settings(ex):
    env = ex.load("globalgamemanagers")
    layers, matrix, gravity, fixed_step, contact_settings = None, None, None, None, None
    for sf in list(env.files.values()):
        for obj in list(getattr(sf, "objects", {}).values()):
            if obj.type.name == "TagManager":
                layers = list(obj.read_typetree()["layers"])
            elif obj.type.name == "PhysicsManager":
                settings = obj.read_typetree()
                matrix = list(settings["m_LayerCollisionMatrix"])
                gravity = list(settings["m_Gravity"].values())
                contact_settings = {
                    "bounce_threshold": settings["m_BounceThreshold"],
                    "contact_offset": settings["m_DefaultContactOffset"],
                    "max_depenetration_velocity": settings["m_DefaultMaxDepenetrationVelocity"],
                    "max_angular_speed": settings["m_DefaultMaxAngularSpeed"],
                    "sleep_energy_threshold": settings["m_SleepThreshold"],
                    "solver_iterations": settings["m_DefaultSolverIterations"],
                    "solver_velocity_iterations": settings["m_DefaultSolverVelocityIterations"],
                    "friction_type": settings["m_FrictionType"],
                    "improved_patch_friction": settings["m_ImprovedPatchFriction"],
                }
            elif obj.type.name == "TimeManager":
                step = obj.read_typetree()["Fixed Timestep"]
                rate = step["m_Rate"]
                fixed_step = step["m_Count"] * rate["m_Denominator"] / rate["m_Numerator"]
    if layers is None or matrix is None or gravity is None or fixed_step is None:
        raise RuntimeError("TagManager, PhysicsManager or TimeManager missing from globalgamemanagers")
    return layers, matrix, gravity, fixed_step, contact_settings


def _pickup_bodies(ex, collector, prefabs):
    bodies, variants = {}, {}
    for owner, _, item in item_prefabs(ex):
        for field in ("PickupDropModel", "Projectile"):
            ref = item.get(field)
            if not _has_pptr(ref):
                continue
            go = ex.pptr(owner, ref).deref().read().m_GameObject.read()
            rigidbody, asset_id, rotation = None, None, None
            for component in go.m_Component:
                reader = component.component.deref()
                if reader.type.name == "Rigidbody":
                    rigidbody = reader.read_typetree()
                elif reader.type.name in ("Transform", "RectTransform"):
                    q = reader.read().m_LocalRotation
                    rotation = [q.x, q.y, q.z, q.w]
                elif reader.type.name == "MonoBehaviour" and ex.script_name(reader) == "Mirror.NetworkIdentity":
                    asset_id = ex.typetree(reader, "Mirror.NetworkIdentity")["_assetId"]
            if rigidbody is None or not asset_id:
                continue
            key = f"pickup:{asset_id}"
            if asset_id not in bodies:
                prefabs[key] = collector.prefab(go)
                bodies[asset_id] = {
                    "mass": rigidbody["m_Mass"],
                    "rotation": rotation,
                    "linear_damping": rigidbody.get("m_LinearDamping", rigidbody.get("m_Drag")),
                    "angular_damping": rigidbody.get("m_AngularDamping", rigidbody.get("m_AngularDrag")),
                    "gravity": bool(rigidbody["m_UseGravity"]),
                    "kinematic": bool(rigidbody["m_IsKinematic"]),
                    "constraints": rigidbody["m_Constraints"],
                    "center_of_mass": None if rigidbody["m_ImplicitCom"] else list(rigidbody["m_CenterOfMass"].values()),
                    "inertia": None if rigidbody["m_ImplicitTensor"] else {
                        "principal": list(rigidbody["m_InertiaTensor"].values()),
                        "rotation": list(rigidbody["m_InertiaRotation"].values()),
                    },
                }
            worldmodel = item.get("<WorldModel>k__BackingField")
            if field == "PickupDropModel" and _has_pptr(worldmodel):
                model = ex.pptr(owner, worldmodel).deref()
                spec = ex.typetree(model, ex.script_name(model))

                def object_key(ref):
                    obj = ex.pptr(model, ref).deref()
                    return obj.assets_file.name, obj.path_id

                enabled = {object_key(ref) for ref in spec["<Colliders>k__BackingField"] if _has_pptr(ref)}
                attachments = {}
                for i, group in enumerate(spec["<Attachments>k__BackingField"]):
                    for ref in group["Group"]:
                        if _has_pptr(ref) and i < 32:
                            obj = object_key(ref)
                            attachments[obj] = attachments.get(obj, 0) | (1 << i)
                item_type = item["ItemTypeId"]
                variants[item_type] = asset_id
                prefabs[f"pickup-item:{item_type}"] = prefabs[key] + collector.prefab(
                    model.read().m_GameObject.read(), enabled, attachments
                )
    return bodies, variants


def wallable_connector_panels(ex, root_go):
    """`WallableSmallNodeRoomConnector` wall panels and raycast origins, or None.

    The two panels are inactive in the prefab; `ServerDetectWalls` activates the ones whose
    0.4 m Default-layer raycast finds no wall. Returns the forced subtree tags (panel GO key ->
    "forward"/"back") and the local raycast origins, so the server can reproduce the detection.
    """
    for comp in root_go.m_Component:
        reader = comp.component.deref()
        if reader.type.name != "MonoBehaviour":
            continue
        if ex.script_name(reader) != "MapGeneration.RoomConnectors.WallableSmallNodeRoomConnector":
            continue
        tree = ex.typetree(reader, ex.script_name(reader))
        if tree is None:
            return None
        forced = {}
        for field, tag in (("_forwardWall", "forward"), ("_backWall", "back")):
            ref = tree.get(field)
            if not ref or not ref.get("m_PathID"):
                continue
            try:
                panel_go = ex.pptr(reader, ref).deref().read()
            except Exception:  # noqa: BLE001
                continue
            forced[_go_key(panel_go)] = tag
        if not forced:
            return None
        return {
            "forced": forced,
            "forward_origin": [tree["_forwardWallRaycastOrigin"][a] for a in "xyz"],
            "back_origin": [tree["_backWallRaycastOrigin"][a] for a in "xyz"],
        }
    return None


def extract_colliders(ex) -> dict:
    """Run after extract_mapgen and extract_elevators, which record the prefab roots."""
    layers, matrix, gravity, fixed_step, contact_settings = _physics_settings(ex)
    collector = _Collector(ex)
    holiday_values = _holiday_values(ex)
    prefabs: dict[str, list[dict]] = {}
    connector_walls: dict[str, dict] = {}
    for key, go in ex.room_game_objects.items():
        excluded = seasonal_clutter_holders(ex, go, holiday_values)
        prefabs[f"room:{key}"] = collector.prefab(go, excluded=excluded)
    for name, go in ex.connector_game_objects.items():
        panels = wallable_connector_panels(ex, go)
        if panels is not None:
            prefabs[f"connector:{name}"] = collector.prefab(go, forced=panels["forced"])
            connector_walls[name] = {
                "forward_origin": panels["forward_origin"],
                "back_origin": panels["back_origin"],
            }
        else:
            prefabs[f"connector:{name}"] = collector.prefab(go)
    for name, go in ex.structure_game_objects.items():
        prefabs[f"structure:{name}"] = collector.prefab(go)
    for name, go in ex.chamber_game_objects.items():
        prefabs[f"elevator:{name}"] = collector.prefab(go)
    bodies, variants = _pickup_bodies(ex, collector, prefabs)
    # AdminToy prefabs with authored colliders (CapybaraToy, the shooting targets): their
    # static geometry, in prefab root space. PrimitiveObjectToy and InvisibleInteractableToy
    # build their colliders at runtime (SetPrimitive / SetCollider); those are not serialized.
    toy_names = {
        "CapybaraToy",
        "sportTargetPrefab",
        "dboyTargetPrefab",
        "binaryTargetPrefab",
    }
    # 15.0 moved the toy prefabs from sharedassets1.assets to resources.assets.
    for sf, obj, _ in ex.monobehaviours(
        ex.load("sharedassets1.assets", "resources.assets"), {"Mirror.NetworkIdentity"}
    ):
        go = ex.game_object(obj)
        if go is None or go.m_Name not in toy_names:
            continue
        transform = _transform_of(go)
        if transform is None or transform.m_Father.m_PathID:
            continue
        key = f"toy:{go.m_Name}"
        if key not in prefabs:
            prefabs[key] = collector.prefab(go)
    primitive_meshes = _builtin_primitive_meshes(ex, collector)
    return {
        "layers": layers,
        "collision_matrix": matrix,
        "dynamics": {"gravity": gravity, "fixed_step": fixed_step, "contact_settings": contact_settings,
                     "pickups": bodies, "variants": variants},
        "meshes": collector.meshes,
        "terrains": collector.terrains,
        "prefabs": prefabs,
        "connector_walls": connector_walls,
        "primitive_meshes": primitive_meshes,
        "failures": collector.failures,
    }


def _builtin_primitive_meshes(ex, collector) -> dict:
    """Unity's built-in primitive meshes (`GameObject.CreatePrimitive`), which
    `PrimitiveObjectToy.SetPrimitive` assigns at runtime. They live in
    `Resources/unity default resources`; the dedicated server build keeps them readable.
    Exported as indices into the shared mesh list, by `UnityEngine.PrimitiveType` name."""
    names = ("Sphere", "Capsule", "Cylinder", "Cube", "Plane", "Quad")
    out = {}
    path = ex.data_dir / "Resources" / "unity default resources"
    if not path.exists():
        return out
    env = UnityPy.load(str(path))
    for obj in env.objects:
        if obj.type.name != "Mesh":
            continue
        m = obj.read()
        if m.m_Name not in names or m.m_Name in out:
            continue
        try:
            h = MeshHandler(m)
            h.process()
            vertices = [c for v in h.m_Vertices for c in v[:3]]
            indices = [i for group in h.get_triangles() for tri in group for i in tri]
        except Exception:  # noqa: BLE001 - unreadable meshes are reported, not fatal
            collector.failures += 1
            continue
        if not vertices or not indices:
            continue
        collector.meshes.append({"vertices": _b64("f", vertices), "indices": _b64("I", indices)})
        out[m.m_Name] = len(collector.meshes) - 1
    return out
