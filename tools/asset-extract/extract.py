"""Prototype world extractor for SLRusted.

Reads the asset files of the user's own SCP:SL dedicated server installation and writes what the
Rust server needs to know about the world into data/world/. Nothing extracted here may be
committed or redistributed (see PLAN.md §2).

Current scope (prototype):
  * build scenes;
  * every NetworkIdentity in the Facility scene (sceneId, assetId, object, position);
  * every networked prefab (assetId -> prefab name, behaviours);
  * room prefabs (RoomIdentifier: name/shape/zone);
  * map generation components of the Facility scene (zone generators, atlas interpreter) with
    their settings; the atlases they reference are exported as PNG.

The build ships without type trees, so MonoBehaviour fields are decoded with type trees generated
from the managed DLLs (TypeTreeGeneratorAPI). That generator fails on some game scripts; those
objects are reported and skipped instead of aborting the run.

Also writes identities.json: every networked object with its NetworkBehaviours (identities.py),
which needs data/schema/schema.json from schema-extract.

Also writes roles.json: human role prefabs with their spawnpoints (roles.py).

Also writes elevators.json: the elevator chamber prefabs (elevators.py).

Also writes colliders.json: the collision geometry of rooms and room connectors (colliders.py),
keyed like mapgen.json's rooms; `extract.py ... colliders` runs only these two steps. The same run
writes chopper.json: the OH-58D's root-motion curves and its `Colliders` activation (chopper.py),
so the server can move and disable the helicopter colliders with the client's animation.

Usage: python extract.py <SCPSL_Data dir> <output dir> [identities|colliders|chopper|items|server_roles|roles|seasonal|cassie]

Also writes server_roles.json: `ServerRoles` of the player prefab, with its badge colours
(server_roles.py); `extract.py ... server_roles` runs only this step.

"""

from __future__ import annotations

import collections
import json
import struct
import sys
from pathlib import Path

import UnityPy
from UnityPy.classes import PPtr
from UnityPy.helpers.TypeTreeGenerator import TypeTreeGenerator

sys.path.insert(0, str(Path(__file__).resolve().parent))  # run with -I, which drops the script dir
from identities import extract_identities  # noqa: E402
from locker_anim import extract_locker_animations  # noqa: E402
from items import extract_items  # noqa: E402
from roles import extract_roles  # noqa: E402
from mapgen import extract_mapgen  # noqa: E402
from colliders import extract_colliders  # noqa: E402
from chopper import extract_chopper  # noqa: E402
from elevators import extract_elevators  # noqa: E402
from server_roles import extract_server_roles  # noqa: E402
from seasonal import extract_seasonal  # noqa: E402
from cassie import extract_cassie  # noqa: E402

FACILITY_SCENE = "Assets/_Scenes/Facility.unity"
PREFAB_FILES = ["sharedassets2.assets", "resources.assets"]
MAP_GENERATION_SCRIPTS = {
    "MapGeneration.SeedSynchronizer",
    "MapGeneration.MapAtlasInterpreter",
    "MapGeneration.AtlasZoneGenerator",
    "MapGeneration.LightContainmentZoneGenerator",
    "MapGeneration.EntranceZoneGenerator",
    "MapGeneration.SingleRoomZoneGenerator",
}

# MonoBehaviour header: m_GameObject PPtr (4+8), m_Enabled u8 padded to 4, m_Script PPtr.
SCRIPT_PPTR_OFFSET = 16


class Extractor:
    def __init__(self, data_dir: Path):
        self.data_dir = data_dir
        self.unity_version = None
        self.generator: TypeTreeGenerator | None = None
        self.script_cache: dict[tuple[int, int, str], str] = {}
        self.failures: collections.Counter[str] = collections.Counter()
        # IBlockStaticBatching classes (from the schema) and AutoMoveAndRotate.
        self.static_blockers: set[str] = {"UnityStandardAssets.Utility.AutoMoveAndRotate"}
        # Prefab roots met by extract_mapgen, for colliders.py: room key -> GameObject, and
        # connector prefab name -> GameObject.
        self.room_game_objects: dict = {}
        self.connector_game_objects: dict = {}
        self.structure_game_objects: dict = {}
        self.chamber_game_objects: dict = {}

    # -- helpers -------------------------------------------------------------------------------

    def _install_ref_fallback(self):
        """Patch UnityPy's managed-reference lookup for stripped files.

        Ref types in stripped SerializedFiles carry no names or nodes, so the
        pure-Python reader cannot resolve `[SerializeReference]` payloads (the
        boost reader fails outright). The fallback generates the concrete
        type's typetree from the game DLLs on demand; managed-reference data
        has no MonoBehaviour header, so that prefix is stripped.
        """
        if getattr(self, "_ref_patch_installed", False):
            return
        self._ref_patch_installed = True
        self._ref_type_cache: dict = {}
        import UnityPy.helpers.TypeTreeHelper as tth

        orig = tth.get_ref_type_node
        extractor = self

        def fallback(ref_object, assetfile):
            try:
                return orig(ref_object, assetfile)
            except Exception:  # noqa: BLE001 - generate the node from the DLLs instead
                pass
            typ = ref_object["type"]
            if isinstance(typ, dict):
                cls, ns, asm = typ["class"], typ["ns"], typ["asm"]
            else:
                cls, ns, asm = getattr(typ, "class"), typ.ns, typ.asm
            if not cls or extractor.generator is None:
                return None
            fullname = f"{ns}.{cls}" if ns else cls
            key = (asm, fullname)
            if key in extractor._ref_type_cache:
                return extractor._ref_type_cache[key]
            dll = asm if asm.endswith(".dll") else f"{asm}.dll"
            root = None
            nested = fullname.rsplit(".", 1)[0] + "+" + fullname.rsplit(".", 1)[1] if "." in fullname else fullname
            for candidate in {fullname, nested}:
                try:
                    nodes = extractor.generator.get_nodes(dll, candidate)
                except Exception:  # noqa: BLE001
                    continue
                stack: list[tuple[int, object]] = []
                root = None
                for node in nodes:
                    node.m_Children = []
                    while stack and stack[-1][0] >= node.m_Level:
                        stack.pop()
                    if stack:
                        stack[-1][1].m_Children.append(node)
                    elif root is None:
                        root = node
                    stack.append((node.m_Level, node))
                if root is not None:
                    break
            if root is not None and root.m_Children:
                first = root.m_Children[0]
                if first.m_Name == "m_GameObject" and "PPtr" in first.m_Type:
                    root.m_Children = [
                        c
                        for c in root.m_Children
                        if c.m_Name not in ("m_GameObject", "m_Enabled", "m_Script", "m_Name")
                    ]
            extractor._ref_type_cache[key] = root
            return root

        tth.get_ref_type_node = fallback

    def load(self, *names: str):
        env = UnityPy.load(*(str(self.data_dir / n) for n in names))
        if self.generator is None:
            first = next(iter(env.files.values()))
            self.unity_version = first.unity_version
            self.generator = TypeTreeGenerator(self.unity_version)
            self.generator.load_local_game(str(self.data_dir.parent))
            self._install_ref_fallback()
        env.typetree_generator = self.generator
        return env

    def script_name(self, obj) -> str:
        """Full class name of a MonoBehaviour's script, read from the raw header."""
        raw = obj.get_raw_data()
        file_id, path_id = struct.unpack_from("<iq", raw, SCRIPT_PPTR_OFFSET)
        key = (file_id, path_id, obj.assets_file.name)
        if key not in self.script_cache:
            try:
                pptr = PPtr[object](m_FileID=file_id, m_PathID=path_id)
                pptr.assetsfile = obj.assets_file
                script = pptr.read()
                self.script_cache[key] = f"{script.m_Namespace}.{script.m_ClassName}".lstrip(".")
            except Exception:  # noqa: BLE001 - unresolved scripts are expected for stripped types
                self.script_cache[key] = "?"
        return self.script_cache[key]

    def typetree(self, obj, script: str) -> dict | None:
        try:
            return obj.read_typetree()
        except Exception:  # noqa: BLE001 - retry via the managed-reference fallback
            pass
        try:
            import UnityPy.helpers.TypeTreeHelper as tth

            saved = tth.read_typetree_boost
            tth.read_typetree_boost = None
            try:
                try:
                    return obj.read_typetree(check_read=True)
                except Exception:  # noqa: BLE001
                    return obj.read_typetree(check_read=False)
            finally:
                tth.read_typetree_boost = saved
        except Exception:  # noqa: BLE001 - generator gaps are reported, not fatal
            self.failures[script] += 1
            return None

    @staticmethod
    def game_object(mb_obj):
        try:
            return mb_obj.read().m_GameObject.read()
        except Exception:  # noqa: BLE001
            pass
        # Raw MonoBehaviour header: m_GameObject PPtr (fileID int32, pathID int64).
        try:
            raw = mb_obj.get_raw_data()
            file_id, path_id = struct.unpack_from("<iq", raw, 0)
            pptr = PPtr[object](m_FileID=file_id, m_PathID=path_id)
            pptr.assetsfile = mb_obj.assets_file
            return pptr.read()
        except Exception:  # noqa: BLE001
            return None

    @staticmethod
    def transform_of(go) -> dict | None:
        """Local position/rotation of the object's own Transform (world space needs the hierarchy)."""
        if go is None:
            return None
        try:
            for comp in go.m_Component:
                t = comp.component.read()
                if t.object_reader.type.name in ("Transform", "RectTransform"):
                    p, r = t.m_LocalPosition, t.m_LocalRotation
                    return {"local_position": [p.x, p.y, p.z], "local_rotation": [r.x, r.y, r.z, r.w]}
        except Exception:  # noqa: BLE001
            return None
        return None

    def monobehaviours(self, env, wanted: set[str]):
        # Resolving script PPtrs loads external files into env.files, so iterate over a snapshot.
        for sf in list(env.files.values()):
            for obj in list(getattr(sf, "objects", {}).values()):
                if obj.type.name != "MonoBehaviour":
                    continue
                script = self.script_name(obj)
                if script in wanted:
                    yield sf, obj, script

    # -- extraction steps ----------------------------------------------------------------------

    def build_scenes(self) -> list[str]:
        env = self.load("globalgamemanagers")
        for obj in env.objects:
            if obj.type.name == "BuildSettings":
                return list(obj.read_typetree()["scenes"])
        raise RuntimeError("BuildSettings not found")

    def scene_identities(self, scene_file: str) -> list[dict]:
        env = self.load(scene_file)
        result = []
        for _, obj, script in self.monobehaviours(env, {"Mirror.NetworkIdentity"}):
            tree = self.typetree(obj, script)
            if tree is None:
                continue
            go = self.game_object(obj)
            result.append({
                "scene_id": f"{tree['sceneId']:016X}",
                "asset_id": tree["_assetId"],
                "server_only": bool(tree.get("serverOnly")),
                "object": go.m_Name if go else None,
                "transform": self.transform_of(go),
            })
        result.sort(key=lambda x: x["scene_id"])
        return result

    def prefabs(self) -> tuple[list[dict], list[dict]]:
        """Networked prefabs and room prefabs from the prefab asset files."""
        wanted = {"Mirror.NetworkIdentity", "MapGeneration.RoomIdentifier", "MapGeneration.Rooms.MultiLevelRoomIdentifier"}
        env = self.load(*PREFAB_FILES)
        identities, rooms = {}, []
        for sf, obj, script in self.monobehaviours(env, wanted):
            go = self.game_object(obj)
            name = go.m_Name if go else None
            if script == "Mirror.NetworkIdentity":
                tree = self.typetree(obj, script)
                if tree is None or not tree.get("_assetId"):
                    continue
                asset_id = tree["_assetId"]
                identities.setdefault(asset_id, {"asset_id": asset_id, "prefab": name, "file": sf.name})
            else:
                tree = self.typetree(obj, script)
                rooms.append({
                    "prefab": name,
                    "file": sf.name,
                    "name": tree.get("Name") if tree else None,
                    "shape": tree.get("Shape") if tree else None,
                    "zone": tree.get("Zone") if tree else None,
                })
        return sorted(identities.values(), key=lambda x: x["asset_id"]), rooms

    def map_generation(self, scene_file: str, out_dir: Path) -> list[dict]:
        """Zone generators and the atlas interpreter from the Facility scene; atlases exported as PNG."""
        env = self.load(scene_file)
        out_dir.mkdir(parents=True, exist_ok=True)
        result = []
        for _, obj, script in self.monobehaviours(env, MAP_GENERATION_SCRIPTS):
            tree = self.typetree(obj, script)
            if tree is None:
                continue
            go = self.game_object(obj)
            atlases = [self.export_texture(obj, ref, out_dir) for ref in tree.get("Atlases", [])]
            fields = {k: v for k, v in tree.items() if not k.startswith("m_") and k != "Atlases"}
            result.append({
                "script": script,
                "object": go.m_Name if go else None,
                "atlases": atlases,
                "fields": self.resolve_pptrs(obj, fields),
            })
        return result

    def export_texture(self, owner, ref: dict, out_dir: Path) -> dict:
        try:
            tex = self.pptr(owner, ref).read()
            png = f"{tex.m_Name}.png"
            tex.image.save(str(out_dir / png))
            return {"name": tex.m_Name, "size": [tex.m_Width, tex.m_Height], "png": png}
        except Exception as e:  # noqa: BLE001
            return {"pptr": [ref["m_FileID"], ref["m_PathID"]], "error": str(e)[:200]}

    @staticmethod
    def pptr(owner, ref: dict):
        p = PPtr[object](m_FileID=ref["m_FileID"], m_PathID=ref["m_PathID"])
        p.assetsfile = owner.assets_file
        return p

    def resolve_pptrs(self, owner, value):
        """Replaces object references with the referenced object's name (or its GameObject's name)."""
        if isinstance(value, dict):
            if set(value) == {"m_FileID", "m_PathID"}:
                if value["m_PathID"] == 0:
                    return None
                try:
                    target = self.pptr(owner, value).read()
                    name = getattr(target, "m_Name", "") or ""
                    if not name and hasattr(target, "m_GameObject"):
                        name = target.m_GameObject.read().m_Name
                    return {"ref": name, "type": target.object_reader.type.name}
                except Exception:  # noqa: BLE001
                    return {"ref": None, "pptr": [value["m_FileID"], value["m_PathID"]]}
            return {k: self.resolve_pptrs(owner, v) for k, v in value.items()}
        if isinstance(value, list):
            return [self.resolve_pptrs(owner, v) for v in value]
        if isinstance(value, bytes):
            return value.hex()
        return value


def write_colliders(ex, out_dir: Path, asset_files: list[str]) -> None:
    colliders = extract_colliders(ex)
    (out_dir / "colliders.json").write_text(json.dumps(colliders), encoding="utf-8")
    count = sum(len(c) for c in colliders["prefabs"].values())
    print(f"colliders.json     {count} colliders in {len(colliders['prefabs'])} prefabs, "
          f"{len(colliders['meshes'])} meshes, {len(colliders['terrains'])} terrains, "
          f"{colliders['failures']} unreadable")
    write_chopper(ex, out_dir, asset_files)


def write_chopper(ex, out_dir: Path, asset_files: list[str]) -> None:
    chopper = extract_chopper(ex, asset_files)
    (out_dir / "chopper.json").write_text(json.dumps(chopper), encoding="utf-8")
    keys = sum(len(c["euler"][0]) for c in chopper["clips"].values())
    print(f"chopper.json       {len(chopper['clips'])} clips, {keys} pose keys")


def write_elevators(ex, scene_file: str, out_dir: Path) -> None:
    elevators = extract_elevators(ex, scene_file)
    (out_dir / "elevators.json").write_text(json.dumps(elevators, indent=1), encoding="utf-8")
    print(f"elevators.json     default chamber {elevators['default']['object']}, "
          f"{len(elevators['custom'])} custom groups")


def write_server_roles(ex, out_dir: Path, prefab_files: list[str]) -> None:
    server_roles = extract_server_roles(ex, prefab_files)
    (out_dir / "server_roles.json").write_text(json.dumps(server_roles, indent=1), encoding="utf-8")
    print(f"server_roles.json  {len(server_roles['named_colors'])} named colours "
          f"({sum(1 for c in server_roles['named_colors'] if c['restricted'])} restricted)")


def main() -> int:
    targets = ([], ["identities"], ["colliders"], ["chopper"], ["items"], ["server_roles"], ["roles"], ["seasonal"], ["cassie"], ["lockers"], ["disguises"])
    if len(sys.argv) not in (3, 4) or sys.argv[3:] not in targets:
        print(__doc__.strip().splitlines()[-1], file=sys.stderr)
        return 2
    data_dir, out_dir = Path(sys.argv[1]), Path(sys.argv[2])
    out_dir.mkdir(parents=True, exist_ok=True)
    ex = Extractor(data_dir)
    if sys.argv[3:] == ["items"]:
        (out_dir / "items.json").write_text(json.dumps(extract_items(ex), indent=1), encoding="utf-8")
        print(f"written item templates to {out_dir}")
        return 0

    identity_files = sorted(p.name for p in data_dir.glob("sharedassets*.assets")) + ["resources.assets"]
    if sys.argv[3:] == ["chopper"]:
        write_chopper(ex, out_dir, identity_files)
        return 0
    if sys.argv[3:] == ["lockers"]:
        animations = extract_locker_animations(ex, identity_files)
        (out_dir / "locker_anim.json").write_text(json.dumps(animations, indent=1), encoding="utf-8")
        total = sum(len(p["chambers"]) for p in animations["prefabs"])
        print(
            f"locker_anim.json   {total} animated chambers in {len(animations['prefabs'])} prefabs"
        )
        if animations["conflicts"]:
            print(f"conflicts          {animations['conflicts']}")
        return 0
    if sys.argv[3:] == ["server_roles"]:
        write_server_roles(ex, out_dir, identity_files)
        return 0
    if sys.argv[3:] == ["roles"]:
        roles = extract_roles(ex, identity_files)
        (out_dir / "roles.json").write_text(json.dumps(roles, indent=1), encoding="utf-8")
        print(f"roles.json         {len(roles)} human roles")
        return 0
    if sys.argv[3:] == ["disguises"]:
        from disguises import extract_disguises

        disguises = extract_disguises(ex)
        (out_dir / "disguises.json").write_text(json.dumps(disguises, indent=1), encoding="utf-8")
        print(f"disguises.json     {len(disguises['disguises'])} SCP-953 disguises")
        return 0
    scenes = ex.build_scenes()
    facility_level = f"level{scenes.index(FACILITY_SCENE)}"
    if sys.argv[3:] == ["seasonal"]:
        seasonal = extract_seasonal(ex, facility_level, identity_files)
        (out_dir / "world").mkdir(parents=True, exist_ok=True)
        (out_dir / "world" / "seasonal.json").write_text(json.dumps(seasonal, indent=1), encoding="utf-8")
        print(f"seasonal.json      {len(seasonal['spawnables'])} spawnables, "
              f"{sum(len(v) for v in seasonal['spawnpoints'].values())} spawnpoints "
              f"in {len(seasonal['spawnpoints'])} rooms")
        return 0
    if sys.argv[3:] == ["cassie"]:
        cassie = extract_cassie(ex, facility_level)
        (out_dir / "cassie.json").write_text(json.dumps(cassie, indent=1), encoding="utf-8")
        print(f"cassie.json        {len(cassie['lines'])} lines from {cassie['database']}")
        return 0
    schema_path = out_dir.parent / "schema" / "schema.json"
    ex.static_blockers |= set(json.loads(schema_path.read_text(encoding="utf-8")).get("static_batching_blockers", []))
    if sys.argv[3:] == ["colliders"]:
        # Room keys are path ids as resolved in this run: mapgen.json is rewritten with them.
        mapgen = extract_mapgen(ex, facility_level)
        (out_dir / "mapgen.json").write_text(json.dumps(mapgen, indent=1), encoding="utf-8")
        write_elevators(ex, facility_level, out_dir)
        write_colliders(ex, out_dir, identity_files)
        return 0
    identities = extract_identities(ex, facility_level, identity_files, schema_path)
    (out_dir / "identities.json").write_text(json.dumps(identities, indent=1), encoding="utf-8")
    behaviours = sum(len(i["behaviours"]) for i in identities["scene"] + identities["prefabs"])
    print(f"identities.json    {len(identities['scene'])} scene objects, {len(identities['prefabs'])} prefabs, "
          f"{behaviours} behaviours, {len(identities['nested'])} nested in other prefabs")
    roles = extract_roles(ex, identity_files)
    (out_dir / "roles.json").write_text(json.dumps(roles, indent=1), encoding="utf-8")
    print(f"roles.json         {len(roles)} human roles")
    if sys.argv[3:] == ["identities"]:
        write_elevators(ex, facility_level, out_dir)
        print(f"typetree failures  {dict(ex.failures)}")
        return 0
    scene_ids = ex.scene_identities(facility_level)
    network_prefabs, rooms = ex.prefabs()
    map_generation = ex.map_generation(facility_level, out_dir / "atlases")
    mapgen = extract_mapgen(ex, facility_level)
    (out_dir / "mapgen.json").write_text(json.dumps(mapgen, indent=1), encoding="utf-8")
    write_elevators(ex, facility_level, out_dir)
    write_colliders(ex, out_dir, identity_files)
    cassie = extract_cassie(ex, facility_level)
    (out_dir / "cassie.json").write_text(json.dumps(cassie, indent=1), encoding="utf-8")
    print(f"cassie.json        {len(cassie['lines'])} lines from {cassie['database']}")
    write_server_roles(ex, out_dir, identity_files)
    items = extract_items(ex)
    (out_dir / "items.json").write_text(json.dumps(items, indent=1), encoding="utf-8")
    from disguises import extract_disguises

    disguises = extract_disguises(ex)
    (out_dir / "disguises.json").write_text(json.dumps(disguises, indent=1), encoding="utf-8")
    print(f"disguises.json     {len(disguises['disguises'])} SCP-953 disguises")

    manifest = {
        "unity_version": ex.unity_version,
        "build_scenes": scenes,
        "facility_scene_file": facility_level,
        "scene_identities": scene_ids,
        "network_prefabs": network_prefabs,
        "room_prefabs": rooms,
        "map_generation": map_generation,
        "typetree_failures": dict(ex.failures.most_common()),
    }
    (out_dir / "world_manifest.json").write_text(json.dumps(manifest, indent=1), encoding="utf-8")

    print(f"unity {ex.unity_version}, facility scene = {facility_level}")
    print(f"scene identities   {len(scene_ids)}")
    print(f"network prefabs    {len(network_prefabs)}")
    print(f"room prefabs       {len(rooms)} (with typetree: {sum(1 for r in rooms if r['name'] is not None)})")
    atlases = [a for g in map_generation for a in g["atlases"]]
    print(f"map generation     {len(map_generation)} components: {', '.join(g['script'].split('.')[-1] for g in map_generation)}")
    print(f"atlases exported   {sum(1 for a in atlases if 'png' in a)}/{len(atlases)}")
    print(f"mapgen.json        {len(mapgen['generators'])} generators, {len(mapgen['rooms'])} rooms, "
          f"{len(mapgen['pair_definitions'])} glyph definitions")
    print(f"items.json         {len(items['items'])} items, "
          f"{sum(1 for i in items['items'] if i['pickup'])} with a pickup prefab")
    print(f"typetree failures  {sum(ex.failures.values())} objects in {len(ex.failures)} scripts")
    print(f"written to {out_dir}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
