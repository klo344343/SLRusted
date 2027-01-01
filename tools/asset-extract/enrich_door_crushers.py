"""Add enabled door-crusher metadata from local Dedicated assets to a private identities export."""

from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from extract import Extractor, PREFAB_FILES
from identities import SCRIPT_DOOR_CRUSHER, SCRIPT_IDENTITY, _door_crusher_settings


def native_crushers(data_dir: Path) -> dict:
    ex = Extractor(data_dir)
    result = {}
    for _, extension, script in ex.monobehaviours(ex.load(*PREFAB_FILES), {SCRIPT_DOOR_CRUSHER}):
        if extension.get_raw_data()[12] != 1:
            continue
        tree = ex.typetree(extension, script)
        go = ex.game_object(extension)
        if tree is None or go is None or not (tree.get("TargetDoor") or {}).get("m_PathID"):
            raise ValueError(f"unresolved enabled crusher {extension.path_id}")
        door = ex.pptr(extension, tree["TargetDoor"]).deref()
        settings = _door_crusher_settings(ex, door, go)
        identities = [
            obj for member in go.m_Component
            if (obj := member.component.deref()).type.name == "MonoBehaviour"
            and ex.script_name(obj) == SCRIPT_IDENTITY
        ]
        if settings is None or len(identities) != 1:
            raise ValueError(f"unsupported crusher geometry or owner at {go.m_Name}")
        identity = ex.typetree(identities[0], SCRIPT_IDENTITY)
        if not identity or not identity["_assetId"] or identity["sceneId"]:
            raise ValueError(f"not a network prefab: {go.m_Name}")
        key = (identity["_assetId"], go.m_Name, ex.script_name(door))
        if key in result:
            raise ValueError(f"ambiguous native crusher: {key}")
        result[key] = settings
    if not result:
        raise ValueError("no enabled crusher prefabs in these assets")
    return result


def enrich(identities: dict, native: dict) -> int:
    for (asset_id, name, script), settings in native.items():
        matches = [
            behaviour
            for prefab in identities["prefabs"]
            if prefab["asset_id"] == asset_id and prefab["object"] == name
            for behaviour in prefab["behaviours"]
            if behaviour["script"] == script and behaviour["path"] == name and behaviour.get("door")
        ]
        if len(matches) != 1:
            raise ValueError(f"expected exactly one matching root door: {(asset_id, name, script)}")
        behaviour = matches[0]
        dest = behaviour.setdefault("settings", {})
        if "crusher" in dest and dest["crusher"] != settings:
            raise ValueError(f"existing crusher metadata differs at {name}")
        dest["crusher"] = settings
    return len(native)


def sha(path: Path) -> str:
    with path.open("rb") as file:
        return hashlib.file_digest(file, "sha256").hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("data_dir", type=Path)
    parser.add_argument("base", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    base_sha = sha(args.base)
    identities = json.loads(args.base.read_text(encoding="utf-8-sig"))
    native = native_crushers(args.data_dir)
    count = enrich(identities, native)
    with args.output.open("x", encoding="utf-8") as file:
        json.dump(identities, file, indent=1, allow_nan=False)
    print(f"added or verified {count} matched authored crusher(s)")
    print(f"vanilla_dll_sha256={sha(args.data_dir / 'Managed' / 'Northwood.SCPSL.dll')}")
    for name in PREFAB_FILES:
        print(f"{name}_sha256={sha(args.data_dir / name)}")
    print(f"base_sha256={base_sha}")
    print(f"output_sha256={sha(args.output)}")


if __name__ == "__main__":
    main()
