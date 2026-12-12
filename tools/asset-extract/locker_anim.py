"""Locker chamber animations for the server's collision world.

`LockerChamber._animator` drives the chamber's flap with an `isOpen` bool, exactly like a door's
`MainAnimator`, but the chamber is not a `NetworkBehaviour`: its clips never reach
`identities.json`, and `mapgen.json` keeps only `has_animator` and the interaction cooldown. The
clips rotate the flap (a hinged leaf) and can also move a `BoxCollider`'s centre, so the server
needs more than the translation-only door panels.

`locker_anim.json` (written by `extract.py ... lockers`) carries, per locker prefab and chamber
path, the two state durations and the animated transforms of the clip that runs closed -> open:
hierarchy path from the locker's identity root, translation delta, rotation delta as a quaternion,
the pivot those rotations are about, and any `m_Center` shift of a collider under them. All of it
is in the identity root's space, which is what the collision world places colliders in.

It also carries `compiled_curves`: the exact streamed polynomial keys of both states, with each
binding's authored local pose and hierarchy chain. The server evaluates them when they are
complete, which reproduces the original curve shape rather than a linear interpolation. The
linear `panels` above stay as the fallback for clips this evaluator cannot drive.
"""

from __future__ import annotations

from door_anim import _matrix_quat, _path_to, _pose_relative, _transform, door_animation

LOCKER_SCRIPTS = {
    "MapGeneration.Distributors.Locker",
    "MapGeneration.Distributors.PedestalScpLocker",
    "MapGeneration.Distributors.ExperimentalWeaponLocker",
}
CHAMBER_SCRIPTS = {
    "MapGeneration.Distributors.LockerChamber",
    "MapGeneration.Distributors.PrecisionLockerChamber",
}


def _chambers(ex, root_go) -> list[dict]:
    """Every `LockerChamber` under a locker's identity that has an animator with panel travel."""
    out: list[dict] = []

    waypoints = {}

    def walk(go):
        for comp in go.m_Component:
            reader = comp.component.deref()
            if reader.type.name != "MonoBehaviour":
                continue
            script = ex.script_name(reader)
            if script == "RelativePositioning.LockerWaypoint":
                tree = ex.typetree(reader, script)
                if tree:
                    chamber = ex.pptr(reader, tree["_trackedChamber"]).read().m_GameObject.read()
                    pose = _pose_relative(go, root_go)
                    bounds = tree["_localBounds"]
                    xyz = lambda v: [v[k] for k in ("x", "y", "z")]
                    waypoints[_path_to(chamber, root_go)] = {
                        "path": _path_to(go, root_go),
                        "position": [row[3] for row in pose[:3]],
                        "rotation": _matrix_quat(pose),
                        "center": xyz(bounds["m_Center"]),
                        "extents": xyz(bounds["m_Extent"]),
                    }
                continue
            if script not in CHAMBER_SCRIPTS:
                continue
            tree = ex.typetree(reader, script)
            if not tree or not (tree.get("_animator") or {}).get("m_PathID"):
                continue
            path = _path_to(go, root_go)
            if path is None:
                continue
            anim = door_animation(
                ex,
                reader,
                tree,
                root_go,
                anim_field="_animator",
                with_rotation=True,
                with_authored=True,
            )
            if anim is None or not anim.get("panels"):
                continue
            out.append(
                {
                    "path": path,
                    "open_time": anim["open_time"],
                    "close_time": anim["close_time"],
                    "panels": anim["panels"],
                    "compiled_curves": anim["compiled_curves"],
                }
            )
        transform = _transform(go)
        for child in transform.m_Children if transform is not None else []:
            walk(child.read().m_GameObject.read())

    walk(root_go)
    for chamber in out:
        if chamber["path"] in waypoints:
            chamber["pickup_waypoint"] = waypoints[chamber["path"]]
    return out


def _same(a, b, tolerance: float = 1e-5) -> bool:
    """Structural equality with float tolerance (room copies differ only in the last bits)."""
    if isinstance(a, dict) and isinstance(b, dict):
        return a.keys() == b.keys() and all(_same(a[k], b[k], tolerance) for k in a)
    if isinstance(a, list) and isinstance(b, list):
        return len(a) == len(b) and all(_same(x, y, tolerance) for x, y in zip(a, b))
    if isinstance(a, float) and isinstance(b, float):
        return abs(a - b) <= tolerance
    return a == b


def extract_locker_animations(ex, prefab_files: list[str]) -> dict:
    """Animated locker chambers, by prefab object name."""
    prefabs: dict[str, dict] = {}
    conflicts: list[str] = []
    for source_file, obj, _ in ex.monobehaviours(ex.load(*prefab_files), LOCKER_SCRIPTS):
        go = ex.game_object(obj)
        if go is None:
            continue
        chambers = _chambers(ex, go)
        if not chambers:
            continue
        name = go.m_Name
        current = prefabs.get(name)
        if current is None:
            prefabs[name] = {"object": name, "file": source_file.name, "chambers": chambers}
        elif not _same(current["chambers"], chambers):
            # Room copies of a prefab normally duplicate it; a different animation under the same
            # name would mean the placement uses a variant this file cannot describe.
            conflicts.append(f"{name} ({current['file']} vs {source_file.name})")
    return {
        "prefabs": [prefabs[name] for name in sorted(prefabs)],
        "conflicts": sorted(set(conflicts)),
    }
