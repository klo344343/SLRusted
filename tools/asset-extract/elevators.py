"""Elevator chambers (`ElevatorManager` in the Facility scene): the default chamber prefab and the
custom ones of some groups, with their timings, bounds and movement curves.

Writes elevators.json: {"default": chamber, "custom": [{"group", "chamber"}]}, a chamber being
its network asset id, object name, ElevatorChamber settings and the panels animated by its inner
door Animator (closed -> open travel in chamber-root space, paths from the prefab root). The
floor doors are separate objects and are extracted with the identities.
"""

from __future__ import annotations

from math import isclose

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


def _nuke_linear_axis_profiles(animation: dict, panels: list[dict], duration: dict) -> None:
    """Keep the two Nuke inner leaves' distinct authored cubic position keys.

    The PB1 controller switches immediately between forward open/close clips at speed 1.
    The leaves translate on local Z only; the existing delta already transforms that
    axis into chamber space. Do not enable this profile for other motions.
    """
    for panel in panels:
        relative_path = panel["path"].split("/", 1)[1]
        phase_keys = {}
        for phase, endpoints in (("open", (0, 1)), ("close", (1, 0))):
            compiled = animation["compiled_curves"][phase]
            time = compiled["clip_duration"]
            if (compiled["speed"] != 1.0 or compiled["transition_duration"] != 0.0
                    or not isclose(time, duration[phase], abs_tol=1e-5)):
                break
            bindings = [b for b in compiled["bindings"] if b["path"] == relative_path]
            if len(bindings) != 1 or bindings[0]["attribute"] != 1:
                break
            x, y, z = bindings[0]["curves"]
            if any(abs(value) > 1e-4 for axis in (x, y) for row in axis
                   if 0 <= row[0] <= time + 1e-5 for value in row[1:]):
                break
            keys = [row for row in z if 0 <= row[0] <= time + 1e-5]
            if len(keys) < 2 or keys[0][0] != 0 or not isclose(keys[-1][0], time, abs_tol=1e-5):
                break
            amplitude = keys[-1 if phase == "open" else 0][-1]
            if not isclose(abs(amplitude), 1.2, abs_tol=1e-5):
                break
            if any(not isclose(keys[index][-1] / amplitude, value, abs_tol=1e-5)
                   for index, value in zip((0, -1), endpoints)):
                break
            phase_keys[phase] = [[row[0], *[v / amplitude for v in row[1:]]] for row in keys]
        if len(phase_keys) == 2:
            panel["phase_keys"] = phase_keys


def _chamber(ex, owner, ref) -> dict:
    reader = ex.pptr(owner, ref).deref()
    script = ex.script_name(reader)
    tree = ex.typetree(reader, script)
    go = reader.read().m_GameObject.read()
    ex.chamber_game_objects[go.m_Name] = go
    asset_id = None
    auto_return_destination_level = None
    for comp in go.m_Component:
        r = comp.component.deref()
        if r.type.name != "MonoBehaviour":
            continue
        component_script = ex.script_name(r)
        if component_script == "Mirror.NetworkIdentity":
            asset_id = ex.typetree(r, component_script)["_assetId"]
        elif component_script == "Interactables.Interobjects.ElevatorAutoReturn":
            settings = ex.typetree(r, component_script)
            if settings is None:
                raise RuntimeError(f"cannot decode {component_script} on {go.m_Name}")
            if settings["m_Enabled"]:
                auto_return_destination_level = settings["_destination"]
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
    if go.m_Name == "ElevatorChamberNuke" and animation is not None:
        _nuke_linear_axis_profiles(animation, panels, {
            "open": tree["_doorOpenTime"], "close": tree["_doorCloseTime"],
        })
    bounds = tree.get("_bounds") or {}
    # Unity Bounds serializes as center + extents (half-size).
    extent = bounds.get("m_Extent") or {}
    bounds_size_from = (
        [2.0 * extent.get(k, 0.0) for k in "xyz"]
        if extent
        else _vec(bounds.get("m_Size", {"x": 0.0, "y": 0.0, "z": 0.0}))
    )
    spawnpoint_destination_level = None
    reset_destination_level = None
    spawnpoint_padding = None
    spawnpoint_height_offset = None
    if "_spawnHandler" in tree:
        handler = ex.pptr(reader, tree["_spawnHandler"]).deref()
        settings = ex.typetree(handler, ex.script_name(handler))
        spawnpoint_destination_level = settings["<SpawnpointDestinationLevel>k__BackingField"]
        reset_destination_level = settings.get("<ResetDestinationLevel>k__BackingField")
        spawnpoint_padding = settings.get("<SpawnpointPadding>k__BackingField")
        spawnpoint_height_offset = settings.get("<SpawnpointHeightOffset>k__BackingField")
    result = {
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
        "reset_destination_level": reset_destination_level,
        "spawnpoint_padding": spawnpoint_padding,
        "spawnpoint_height_offset": spawnpoint_height_offset,
        "auto_return_destination_level": auto_return_destination_level,
    }
    if go.m_Name == "DiagonalCargoElevator_GateB" and script == "Interactables.Interobjects.DiagonalCargoElevatorChamber":
        from pb1_gate_b_anim_probe import probe_extractor

        result["gate_b_animation"] = probe_extractor(ex)
    return result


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
