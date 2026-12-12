"""Elevator chambers (`ElevatorManager` in the Facility scene): the default chamber prefab and the
custom ones of some groups, with their timings, bounds and movement curves.

Writes elevators.json: {"default": chamber, "custom": [{"group", "chamber"}]}, a chamber being
its network asset id, object name, ElevatorChamber settings and the panels animated by its inner
door Animator (closed -> open travel in chamber-root space, paths from the prefab root). The
floor doors are separate objects and are extracted with the identities.
"""

from __future__ import annotations

from door_anim import door_animation

SCRIPT_MANAGER = "Interactables.Interobjects.ElevatorManager"
SCRIPT_CHAMBER = "Interactables.Interobjects.ElevatorChamber"


def _vec(v) -> list[float]:
    return [v["x"], v["y"], v["z"]]


def _curve(c) -> dict:
    def f(v):
        if isinstance(v, float) and v in (float("inf"), float("-inf")):
            return "Infinity" if v > 0 else "-Infinity"
        return v
    return {
        "keys": [
            {k: f(key[k]) for k in ("time", "value", "inSlope", "outSlope", "weightedMode", "inWeight", "outWeight")}
            for key in c["m_Curve"]
        ],
        "pre_infinity": c["m_PreInfinity"],
        "post_infinity": c["m_PostInfinity"],
    }


def _chamber(ex, owner, ref) -> dict:
    reader = ex.pptr(owner, ref).deref()
    script = ex.script_name(reader)
    tree = ex.typetree(reader, script)
    go = reader.read().m_GameObject.read()
    ex.chamber_game_objects[go.m_Name] = go
    asset_id = None
    for comp in go.m_Component:
        r = comp.component.deref()
        if r.type.name == "MonoBehaviour" and ex.script_name(r) == "Mirror.NetworkIdentity":
            asset_id = ex.typetree(r, "Mirror.NetworkIdentity")["_assetId"]
    # `ElevatorChamber.SetInnerDoor`: the bool drives `_doorAnimator`, which slides the inner
    # leaves of the custom chambers (the gate chambers' leaf is a separate Door collider and is
    # extracted with the floor doors). Only translations are needed: the leaves slide, they do not
    # rotate. The paths from the animator are prefixed with the prefab root to match colliders.json.
    # 15.0: ElevatorChamber is abstract; StandardElevatorChamber keeps _doorAnimator/curves/bounds,
    # MiniwaveElevatorChamber and DiagonalCargoElevatorChamber have their own fields instead.
    animation = (
        door_animation(ex, reader, tree, go, anim_field="_doorAnimator")
        if "_doorAnimator" in tree
        else None
    )
    panels = (
        [
            {"path": f"{go.m_Name}/{p['path']}", "delta": p["delta"]}
            for p in animation["panels"]
            if "delta" in p
        ]
        if animation is not None
        else []
    )
    bounds = tree.get("_bounds") or {}
    # Unity Bounds serializes as center + extents (half-size).
    extent = bounds.get("m_Extent") or {}
    bounds_size_from = (
        [2.0 * extent.get(k, 0.0) for k in "xyz"]
        if extent
        else _vec(bounds.get("m_Size", {"x": 0.0, "y": 0.0, "z": 0.0}))
    )
    spawnpoint_destination_level = None
    if "_spawnHandler" in tree:
        handler = ex.pptr(reader, tree["_spawnHandler"]).deref()
        settings = ex.typetree(handler, ex.script_name(handler))
        spawnpoint_destination_level = settings["<SpawnpointDestinationLevel>k__BackingField"]
    return {
        "asset_id": asset_id,
        "object": go.m_Name,
        "chamber_kind": script,
        "door_panels": panels,
        "bounds_center": _vec(tree["_boundsCenter"]) if "_boundsCenter" in tree else _vec(bounds.get("m_Center", {"x": 0.0, "y": 0.0, "z": 0.0})),
        "bounds_size": tree.get("_boundsSize", bounds_size_from[0]),
        "bounds_height": tree.get("_boundsHeight", bounds_size_from[1]),
        "door_open_time": tree.get("_doorOpenTime", 0.0),
        "door_close_time": tree.get("_doorCloseTime", 0.0),
        # 15.0 renamed _animationTime to _travelTime on the abstract base.
        "animation_time": tree.get("_animationTime", tree.get("_travelTime", 0.0)),
        "travel_time": tree.get("_travelTime", tree.get("_animationTime", 0.0)),
        "teleport_relative_time": tree.get("_teleportRelativeTime", 0.0),
        "rotation_time": tree.get("_rotationTime", 0.0),
        "lag_compensation": tree.get("_serverLagCompensation", 0.0),
        "translation_curve": _curve(tree["_translationCurve"]) if "_translationCurve" in tree else None,
        "rotation_curve": _curve(tree["_rotationCurve"]) if "_rotationCurve" in tree else None,
        "departure_translation_curve": _curve(tree["_departureTranslationCurve"]) if "_departureTranslationCurve" in tree else None,
        "arrival_translation_curve": _curve(tree["_arrivalTranslationCurve"]) if "_arrivalTranslationCurve" in tree else None,
        "bounds_length_scale": tree.get("_boundsLengthScale"),
        "spawnpoint_destination_level": spawnpoint_destination_level,
    }


def extract_elevators(ex, scene_file: str) -> dict:
    env = ex.load(scene_file)
    found = [(obj, ex.typetree(obj, SCRIPT_MANAGER)) for _, obj, _ in ex.monobehaviours(env, {SCRIPT_MANAGER})]
    if len(found) != 1:
        raise RuntimeError(f"expected one ElevatorManager, found {len(found)}")
    obj, tree = found[0]
    return {
        "default": _chamber(ex, obj, tree["_defaultChamber"]),
        "custom": [{"group": c["Group"], "chamber": _chamber(ex, obj, c["Prefab"])} for c in tree["_customChambers"]],
    }
