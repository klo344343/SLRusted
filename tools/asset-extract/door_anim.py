"""Door animation settings for the server's door collision simulation.

`BasicDoor` drives its panels with an Animator whose `isOpen` bool selects the open or closed
state; `DoorVariant.Update` keeps the colliders solid while opening and turns them into triggers
while closing until `AnticheatPassageApproved` stops approving passage. The server reproduces
that with the animation's timing and the panels' travel:

  * the open/closed state durations come from the AnimatorController's state machine
    (`m_Clip` length / |`m_Speed`| plus the transition's fixed duration);
  * each animated panel's travel comes from the clip's `m_ValueArrayDelta` (start/stop local
    positions) matched to hierarchy paths by CRC32 (`genericBindings`), expressed in the
    identity root's space so the collision world can offset the panel's colliders;
  * `_stateMoveable`/`_stateStator` rest positions and `_stateMinDis`/`_stateMaxDis` give
    `GetExactState`.

The clips' exact curves live in the compressed `m_StreamedClip`, which this extractor does not
decode: the server interpolates linearly between the confirmed start and stop poses. That is an
approximation of the original curve shape, not a copy of it; the endpoints and timings are exact.
"""

from __future__ import annotations

import zlib
import math

from identities import _transform, _trs, _mul, _qmul
from chopper import _streamed_frames


def _crc(path: str) -> int:
    return zlib.crc32(path.encode("utf-8")) & 0xFFFFFFFF


# `EditorCurveBinding.attribute` values for a Transform: m_LocalPosition (3 curves),
# m_LocalRotation quaternion (4), m_LocalScale (3) and localEulerAnglesRaw (3 when the binding
# carries all three axes, 1 for a single-axis Euler hint). `m_MuscleClip.m_ValueArrayDelta` holds
# one start/stop pair per *curve*, in binding order, so a binding's first value is the running sum
# of the previous bindings' curve counts - not `i * 3`.
_LOCAL_EULER_ALL = 4

# `m_Center` of a BoxCollider, by component (`typeID` 65 is BoxCollider). `m_Size` is ignored:
# the only clip that animates it (`StdLockerA`) changes the door box by 2.7%, under a centimetre
# of the leaf's collision thickness, while `m_Center` moves the whole shape.
_CENTER_AXES = {_crc("m_Center.x"): 0, _crc("m_Center.y"): 1, _crc("m_Center.z"): 2}


def _binding_curves(binding: dict) -> int:
    attribute = binding.get("attribute")
    if attribute == 2:
        return 4
    if attribute in (1, 3):
        return 3
    if attribute == 4:
        return 3 if binding.get("customType") == _LOCAL_EULER_ALL else 1
    return 1


def _curve_start(tree: dict) -> dict[int, int]:
    """The first `m_ValueArrayDelta` index of every generic binding, by binding index."""
    bindings = tree.get("m_ClipBindingConstant", {}).get("genericBindings", [])
    starts = {}
    curve = 0
    for i, binding in enumerate(bindings):
        starts[i] = curve
        curve += _binding_curves(binding)
    return starts


def _local_trs(go) -> dict | None:
    """A GameObject's authored local transform, as written by `Transform`."""
    t = _transform(go)
    if t is None:
        return None
    p, q, sc = t.m_LocalPosition, t.m_LocalRotation, t.m_LocalScale
    return {
        "local_position": [p.x, p.y, p.z],
        "local_rotation": [q.x, q.y, q.z, q.w],
        "local_scale": [sc.x, sc.y, sc.z],
    }


def _authored_chain(go, root_go) -> list[dict] | None:
    """The authored local transforms from `root_go` (exclusive) down to `go` (inclusive).

    A native evaluator walks this chain to rebuild the world pose: animated nodes take their
    sampled local transform, every other node keeps the authored one. This is what makes an
    animated ancestor carry a static descendant even when the descendant has no clip binding.
    """
    chain = []
    root_id = root_go.object_reader.path_id
    cur = go
    while cur is not None:
        if cur.object_reader.path_id == root_id:
            break
        path = _path_to(cur, root_go)
        local = _local_trs(cur)
        if path is None or local is None:
            return None
        chain.append({"path": path, **local})
        t = _transform(cur)
        if t is None or not t.m_Father.m_PathID:
            return None
        cur = t.m_Father.read().m_GameObject.read()
    chain.reverse()
    return chain


def _compiled_transform_curves(
    clip_reader, anim_go, root_go, with_authored: bool = False
) -> list[dict]:
    """Preserve streamed Transform polynomial keys and their hierarchy frames verbatim.

    This is source data for an Animator evaluator, not a sampled approximation. Bindings with
    no streamed keys are omitted; callers must not treat an omitted curve as an evaluated pose.
    `with_authored` additionally records the authored local pose and hierarchy chain of every
    binding, which an evaluator needs as the reference pose the clip moves away from.
    """
    tree = clip_reader.read_typetree()
    bindings = tree.get("m_ClipBindingConstant", {}).get("genericBindings", [])
    starts = _curve_start(tree)
    by_curve: dict[int, list[list[float]]] = {}
    for time, keys in _streamed_frames(clip_reader.read()):
        if not math.isfinite(time):
            continue
        for index, coeff in keys:
            if all(math.isfinite(value) for value in coeff):
                by_curve.setdefault(index, []).append([float(time), *map(float, coeff)])
    result = []
    for index, binding in enumerate(bindings):
        if binding.get("typeID") != 4 or binding.get("attribute") not in (1, 2, 4):
            continue
        hashed = binding.get("path", 0)
        relative = _crc_path(hashed, anim_go) if hashed else ""
        go = _find_go(anim_go, relative) if relative else anim_go
        if go is None:
            continue
        path = _path_to(go, root_go)
        parent = _transform(go).m_Father
        parent_go = parent.read().m_GameObject.read() if parent.m_PathID else root_go
        parent_pose = _pose_relative(parent_go, root_go)
        if path is None or parent_pose is None:
            continue
        first = starts[index]
        curves = [by_curve.get(first + axis, []) for axis in range(_binding_curves(binding))]
        if not any(curves):
            continue
        entry = {"path": path, "attribute": binding["attribute"],
                 "custom_type": binding.get("customType", 0),
                 "parent_matrix": parent_pose, "curves": curves}
        if with_authored:
            local = _local_trs(go)
            chain = _authored_chain(go, root_go)
            if local is None or chain is None:
                continue
            entry["local"] = local
            entry["chain"] = chain
        result.append(entry)
    return result


def _qnorm(q: list[float]) -> list[float]:
    length = sum(v * v for v in q) ** 0.5
    if length < 1e-12:
        return [0.0, 0.0, 0.0, 1.0]
    return [v / length for v in q]


def _qconj(q: list[float]) -> list[float]:
    return [-q[0], -q[1], -q[2], q[3]]


def _euler_quat(x: float, y: float, z: float) -> list[float]:
    """Unity's euler angles (degrees, applied Z then X then Y) as a quaternion."""
    import math

    hx, hy, hz = (math.radians(v) * 0.5 for v in (x, y, z))
    cx, sx = math.cos(hx), math.sin(hx)
    cy, sy = math.cos(hy), math.sin(hy)
    cz, sz = math.cos(hz), math.sin(hz)
    qx = [sx, 0.0, 0.0, cx]
    qy = [0.0, sy, 0.0, cy]
    qz = [0.0, 0.0, sz, cz]
    return _qnorm(_qmul(_qmul(qy, qx), qz))


def _matrix_quat(m: list[list[float]]) -> list[float]:
    """The rotation part of a 4x4 matrix as a quaternion (columns are normalised first, so a
    uniformly scaled parent still yields a rotation)."""
    import math

    columns = [[m[r][c] for r in range(3)] for c in range(3)]
    lengths = [max(sum(v * v for v in column) ** 0.5, 1e-12) for column in columns]
    a, b, c = ([column[k] / lengths[k] for k in range(3)] for column in columns)
    if a[0] * (b[1] * c[2] - b[2] * c[1]) - b[0] * (a[1] * c[2] - a[2] * c[1]) + c[0] * (a[1] * b[2] - a[2] * b[1]) < 0:
        a = [-v for v in a]
    trace = a[0] + b[1] + c[2]
    if trace > 0.0:
        s = math.sqrt(trace + 1.0) * 2.0
        q = [(b[2] - c[1]) / s, (c[0] - a[2]) / s, (a[1] - b[0]) / s, 0.25 * s]
    elif a[0] > b[1] and a[0] > c[2]:
        s = math.sqrt(1.0 + a[0] - b[1] - c[2]) * 2.0
        q = [0.25 * s, (b[0] + a[1]) / s, (c[0] + a[2]) / s, (b[2] - c[1]) / s]
    elif b[1] > c[2]:
        s = math.sqrt(1.0 + b[1] - a[0] - c[2]) * 2.0
        q = [(b[0] + a[1]) / s, 0.25 * s, (c[1] + b[2]) / s, (c[0] - a[2]) / s]
    else:
        s = math.sqrt(1.0 + c[2] - a[0] - b[1]) * 2.0
        q = [(c[0] + a[2]) / s, (c[1] + b[2]) / s, 0.25 * s, (a[1] - b[0]) / s]
    return _qnorm(q)


def _pose_relative(go, root_go):
    """The GameObject's 4x4 pose in the identity root's space (Gauss-Jordan inverse of the root
    pose, so scaled/rotated ancestors are handled)."""
    def pose(x):
        t = _transform(x)
        m = _trs(t)
        if t.m_Father.m_PathID:
            m = _mul(pose(t.m_Father.read().m_GameObject.read()), m)
        return m

    base = pose(root_go)
    target = pose(go)
    aug = [list(row) + [float(i == j) for j in range(4)] for i, row in enumerate(base)]
    for col in range(4):
        piv = max(range(col, 4), key=lambda r: abs(aug[r][col]))
        aug[col], aug[piv] = aug[piv], aug[col]
        d = aug[col][col]
        if abs(d) < 1e-12:
            return None
        aug[col] = [v / d for v in aug[col]]
        for r in range(4):
            if r != col:
                f = aug[r][col]
                aug[r] = [a - f * b for a, b in zip(aug[r], aug[col])]
    inv = [row[4:] for row in aug]
    return _mul(inv, target)


def _path_to(go, stop_go) -> str | None:
    """Hierarchy path from `stop_go` (exclusive) down to `go`, or None outside it."""
    stop_id = stop_go.object_reader.path_id if stop_go is not None else None
    names = []
    cur = go
    while cur is not None:
        if stop_id is not None and cur.object_reader.path_id == stop_id:
            return "/".join(reversed(names))
        names.append(cur.m_Name)
        t = _transform(cur)
        if t is None or not t.m_Father.m_PathID:
            return None
        cur = t.m_Father.read().m_GameObject.read()
    return None


def _panels(ex, owner, clip_reader, anim_go, root_go, with_rotation: bool = False) -> list[dict]:
    """The clip's animated transforms as panels, in binding order: hierarchy path from the
    identity root, the closed -> open translation in the identity root's space and, when
    `with_rotation` is set, the rotation delta as a quaternion in that space, its pivot (the
    panel's origin) and a BoxCollider `m_Center` shift. The clip is read in its forward direction
    (start -> stop); callers pass the clip that plays closed -> open."""
    tree = clip_reader.read_typetree()
    binds = tree.get("m_ClipBindingConstant", {}).get("genericBindings", [])
    deltas = tree.get("m_MuscleClip", {}).get("m_ValueArrayDelta", [])
    starts = _curve_start(tree)
    resolved: dict[int, tuple | None] = {}
    found: dict[str, dict] = {}
    order: list[str] = []

    def resolve(hash_value: int):
        if hash_value not in resolved:
            # A path hash of 0 is the animator's own GameObject (the clip writes its local
            # transform); everything else is a descendant path.
            if hash_value == 0:
                match = anim_go
            else:
                path = _crc_path(hash_value, anim_go)
                match = _find_go(anim_go, path) if path else None
            full_path = _path_to(match, root_go) if match is not None else None
            rel = _pose_relative(match, root_go) if match is not None else None
            if not full_path or rel is None:
                resolved[hash_value] = None
            else:
                parent = _transform(match).m_Father
                parent_go = parent.read().m_GameObject.read() if parent.m_PathID else root_go
                parent_rel = _pose_relative(parent_go, root_go)
                # The rotation is about the panel's own origin at the authored pose.
                pivot = [rel[r][3] for r in range(3)]
                resolved[hash_value] = (
                    None if parent_rel is None else (full_path, parent_rel, pivot)
                )
        return resolved[hash_value]

    for i, b in enumerate(binds):
        first = starts.get(i, 0)
        if with_rotation and b.get("typeID") == 65:
            axis = _CENTER_AXES.get(b.get("attribute"))
            if axis is None or first >= len(deltas):
                continue
            hit = resolve(b["path"])
            if hit is None:
                continue
            full_path = hit[0]
            entry = found.get(full_path)
            if entry is None:
                entry = {"path": full_path, "center": [0.0, 0.0, 0.0]}
                found[full_path] = entry
                order.append(full_path)
            entry["center"][axis] = deltas[first]["m_Stop"] - deltas[first]["m_Start"]
            continue
        if b.get("typeID") != 4:
            continue
        attribute = b.get("attribute")
        custom = b.get("customType", 0)
        is_position = attribute == 1 and custom == 0
        is_quaternion = with_rotation and attribute == 2
        is_euler = with_rotation and attribute == 4 and custom == _LOCAL_EULER_ALL
        if not (is_position or is_quaternion or is_euler):
            continue
        hit = resolve(b["path"])
        if hit is None:
            continue
        full_path, parent_rel, pivot = hit
        entry = found.get(full_path)
        if entry is None:
            entry = {"path": full_path, "delta": [0.0, 0.0, 0.0]}
            found[full_path] = entry
            order.append(full_path)
        if is_position:
            if first + 2 >= len(deltas):
                continue
            local = [
                deltas[first + k]["m_Stop"] - deltas[first + k]["m_Start"] for k in range(3)
            ]
            entry["delta"] = [
                sum(parent_rel[r][k] * local[k] for k in range(3)) for r in range(3)
            ]
            continue
        if is_quaternion:
            if first + 3 >= len(deltas):
                continue
            q0 = _qnorm([deltas[first + k]["m_Start"] for k in range(4)])
            q1 = _qnorm([deltas[first + k]["m_Stop"] for k in range(4)])
        else:
            if first + 2 >= len(deltas):
                continue
            q0 = _euler_quat(*[deltas[first + k]["m_Start"] for k in range(3)])
            q1 = _euler_quat(*[deltas[first + k]["m_Stop"] for k in range(3)])
        # The clip writes the transform's local rotation: the delta lives in the parent's frame,
        # while the collision world needs it in the identity root's axes, about the panel origin.
        parent_q = _matrix_quat(parent_rel)
        delta_q = _qmul(_qmul(parent_q, _qmul(q1, _qconj(q0))), _qconj(parent_q))
        entry["rotation"] = delta_q
        entry["pivot"] = pivot

    panels = []
    for full_path in order:
        entry = found[full_path]
        if "center" in entry:
            if all(abs(v) < 1e-6 for v in entry["center"]):
                continue
            panels.append({"path": full_path, "center": entry["center"]})
            continue
        delta = entry["delta"]
        rotation = entry.get("rotation")
        if rotation is not None and abs(abs(rotation[3]) - 1.0) < 1e-6:
            rotation = None
        if all(abs(v) < 1e-6 for v in delta) and (rotation is None or not with_rotation):
            continue
        if rotation is None:
            panels.append({"path": full_path, "delta": delta})
        else:
            panels.append(
                {
                    "path": full_path,
                    "delta": delta,
                    "rotation": rotation,
                    "pivot": entry["pivot"],
                }
            )
    return panels


def _state_panels(ex, owner, tree, root_go, panels) -> dict | None:
    """`GetExactState`'s moveable/stator rest positions (identity-root space), the distance range,
    and which panel drives the moveable (its displacement per unit progress)."""
    out = {}
    rests = {}
    for key, field in (("moveable", "_stateMoveable"), ("stator", "_stateStator")):
        ref = tree.get(field) or {}
        if not ref.get("m_PathID"):
            return None
        try:
            tr = ex.pptr(owner, ref).deref().read()
            go = tr.m_GameObject.read()
            path = _path_to(go, root_go)
            rel = _pose_relative(go, root_go)
        except Exception:  # noqa: BLE001 - missing transforms are reported as absent
            return None
        if path is None or rel is None:
            return None
        out[key] = path
        rests[key] = [rel[i][3] for i in range(3)]
    out["moveable_rest"] = rests["moveable"]
    out["stator_rest"] = rests["stator"]
    out["min_dis"] = float(tree.get("_stateMinDis", 0.0))
    out["max_dis"] = float(tree.get("_stateMaxDis", 0.0))
    # The moveable rides every animated ancestor (and itself): its displacement per unit
    # progress is the sum of their root-space deltas (translations compose additively).
    drive = [0.0, 0.0, 0.0]
    for p in panels:
        if not p.get("delta"):
            continue
        if out["moveable"] == p["path"] or out["moveable"].startswith(p["path"] + "/"):
            drive = [drive[k] + p["delta"][k] for k in range(3)]
    out["drive_delta"] = drive
    return out


def blast_door_animation(ex, owner, go, root_go) -> dict | None:
    """`BlastDoor`'s animation: the `IsOpen` bool flips between a clip that holds the open pose
    and a clip that slides the two leaves shut.

    Unlike `BasicDoor` there is no `GetExactState`; the object only drives an Animator. The open
    state's clip holds the leaves apart (constant keys), the closing clip runs from that pose to
    the authored one. `close_time` is the closing clip's length; the opening transition is
    normalized to the closed state's length, which is the same clip, so both directions take it.
    """
    anim = None
    for comp in go.m_Component:
        component = comp.component.deref()
        if component.type.name == "Animator":
            anim = component
            break
    if anim is None:
        return None
    try:
        anim_tree = anim.read_typetree()
        ctrl_ref = anim_tree.get("m_Controller") or {}
        if not ctrl_ref.get("m_PathID"):
            return None
        ctrl = ex.pptr(anim, ctrl_ref).deref()
        ct = ctrl.read_typetree()
        anim_go = anim.read().m_GameObject.read()
    except Exception:  # noqa: BLE001 - objects without a readable controller are skipped
        return None
    controller = ct.get("m_Controller") or {}
    machines = controller.get("m_StateMachineArray") or []
    if not machines:
        return None
    sm = machines[0]["data"]
    states = sm.get("m_StateConstantArray") or []
    clips = ct.get("m_AnimationClips") or []
    values = (controller.get("m_Values") or {}).get("data", {}).get("m_ValueArray", [])
    event_ids = set()
    for s in states:
        for t in s["data"].get("m_TransitionConstantArray", []):
            for c in t["data"].get("m_ConditionConstantArray", []):
                event_ids.add(c["data"]["m_EventID"])
    is_open_id = None
    for v in values:
        if v["m_ID"] in event_ids and v.get("m_Type") == 4:
            is_open_id = v["m_ID"]
            break
    if is_open_id is None:
        return None

    def clip_of(state):
        d = state["data"]
        trees = d.get("m_BlendTreeConstantArray") or []
        if not trees:
            return None
        nodes = trees[0]["data"].get("m_NodeArray") or []
        if not nodes:
            return None
        clip_id = nodes[0]["data"].get("m_ClipID", -1)
        if clip_id < 0 or clip_id >= len(clips):
            return None
        if d.get("m_Speed", 1.0) <= 0:
            return None
        reader = ex.pptr(ctrl, clips[clip_id]).deref()
        length = reader.read_typetree().get("m_MuscleClip", {}).get("m_StopTime", 0.0)
        return {"reader": reader, "duration": length / abs(d.get("m_Speed", 1.0))}

    closed_index = None
    open_index = None
    for i, s in enumerate(states):
        for t in s["data"].get("m_TransitionConstantArray", []):
            for c in t["data"].get("m_ConditionConstantArray", []):
                cd = c["data"]
                if cd["m_EventID"] != is_open_id or cd["m_ConditionMode"] != 1:
                    continue
                dest = t["data"].get("m_DestinationState", -1)
                if 0 <= dest < len(states) and dest != i:
                    closed_index, open_index = i, dest
    if closed_index is None:
        return None
    closed = clip_of(states[closed_index])
    opened = clip_of(states[open_index])
    if closed is None or opened is None:
        return None
    # The open state's clip holds the resting open pose; the closed state's clip runs from the
    # open pose to the authored one, so its stop keys are the closed pose.
    open_keys = _clip_keys(opened["reader"], anim_go)
    closed_keys = _clip_keys(closed["reader"], anim_go)
    panels = []
    for path, open_value in open_keys.items():
        closed_value = closed_keys.get(path)
        if closed_value is None:
            continue
        delta = [open_value[k] - closed_value[k] for k in range(3)]
        if all(abs(v) < 1e-6 for v in delta):
            continue
        match = _find_go(anim_go, path)
        if match is None:
            continue
        full_path = _path_to(match, root_go)
        if full_path is None:
            continue
        parent = _transform(match).m_Father
        parent_go = parent.read().m_GameObject.read() if parent.m_PathID else root_go
        parent_rel = _pose_relative(parent_go, root_go)
        if parent_rel is None:
            continue
        root_delta = [sum(parent_rel[r][k] * delta[k] for k in range(3)) for r in range(3)]
        panels.append({"path": full_path, "delta": root_delta})
    if not panels:
        return None
    return {
        "open_time": max(opened["duration"], 0.001),
        "close_time": max(closed["duration"], 0.001),
        "panels": panels,
    }


def _clip_keys(clip_reader, anim_go) -> dict[str, list[float]]:
    """The clip's `m_LocalPosition` stop keys by hierarchy path from the animator."""
    tree = clip_reader.read_typetree()
    binds = tree.get("m_ClipBindingConstant", {}).get("genericBindings", [])
    deltas = tree.get("m_MuscleClip", {}).get("m_ValueArrayDelta", [])
    starts = _curve_start(tree)
    out = {}
    for i, b in enumerate(binds):
        if b.get("attribute") != 1 or b.get("typeID") != 4 or b.get("customType") != 0:
            continue
        first = starts.get(i, 0)
        if first + 2 >= len(deltas):
            continue
        path = _crc_path(b["path"], anim_go)
        if path is None:
            continue
        out[path] = [deltas[first + k]["m_Stop"] for k in range(3)]
    return out


def _crc_path(hash_value, anim_go) -> str | None:
    """The hierarchy path from `anim_go` whose CRC32 is `hash_value`."""
    match = []

    def walk(go, path):
        if match:
            return
        t = _transform(go)
        if t is None:
            return
        for child_ptr in t.m_Children:
            child = child_ptr.read()
            child_go = child.m_GameObject.read()
            child_path = f"{path}/{child_go.m_Name}" if path else child_go.m_Name
            if _crc(child_path) == hash_value:
                match.append(child_path)
                return
            walk(child_go, child_path)

    walk(anim_go, "")
    return match[0] if match else None


def _find_go(anim_go, path):
    """The GameObject at a hierarchy path below `anim_go`."""
    if not path:
        return None
    cur = anim_go
    for part in path.split("/"):
        found = None
        t = _transform(cur)
        if t is None:
            return None
        for child_ptr in t.m_Children:
            child_go = child_ptr.read().m_GameObject.read()
            if child_go.m_Name == part:
                found = child_go
                break
        if found is None:
            return None
        cur = found
    return cur


def door_animation(
    ex,
    owner,
    tree,
    root_go,
    anim_field: str = "MainAnimator",
    with_rotation: bool = False,
    with_authored: bool = False,
) -> dict | None:
    """The animation settings of a `DoorVariant` (`MainAnimator`) or a `LockerChamber`
    (`_animator`), or None when it has no usable Animator. `with_rotation` also records the
    clip's rotation and BoxCollider-centre bindings; the door schema keeps translation only.
    `with_authored` keeps each streamed binding's authored local pose and hierarchy chain, which
    a native evaluator needs to rebuild the world pose; the door schema omits it."""
    ref = tree.get(anim_field) or {}
    try:
        if ref.get("m_PathID"):
            anim = ex.pptr(owner, ref).deref()
        elif tree.get("_mainDriver", {}).get("m_PathID"):
            # 15.0: DoorVariant.MainAnimator is gone; the door's `_mainDriver`
            # (AnimatorDoorDriver) finds its Animator with GetComponent on the
            # same GameObject.
            driver = ex.pptr(owner, tree["_mainDriver"]).deref()
            if ex.script_name(driver) != "Interactables.Interobjects.DoorUtils.AnimatorDoorDriver":
                return None
            driver_go = ex.game_object(driver)
            if driver_go is None:
                return None
            anim = None
            for comp in driver_go.m_Component:
                component = comp.component.deref()
                if component.type.name == "Animator":
                    anim = component
                    break
            if anim is None:
                return None
        else:
            return None
        anim_tree = anim.read_typetree()
        ctrl_ref = anim_tree.get("m_Controller") or {}
        if not ctrl_ref.get("m_PathID"):
            return None
        ctrl = ex.pptr(anim, ctrl_ref).deref()
        ct = ctrl.read_typetree()
        anim_go = anim.read().m_GameObject.read()
    except Exception:  # noqa: BLE001
        return None
    # AnimatorOverrideController (e.g. the Gate A chamber): its states live on the
    # referenced base controller, and state clips resolve through the override list.
    clip_overrides = {}
    if isinstance(ct.get("m_Clips"), list) and isinstance(ct.get("m_Controller"), dict):
        base_ref = ct["m_Controller"]
        if base_ref.get("m_PathID"):
            try:
                base = ex.pptr(ctrl, base_ref).deref()
                base_ct = base.read_typetree()
            except Exception:  # noqa: BLE001
                return None
            for entry in ct["m_Clips"]:
                orig = entry.get("m_OriginalClip") or {}
                over = entry.get("m_OverrideClip") or {}
                if orig.get("m_PathID") and over.get("m_PathID"):
                    clip_overrides[(orig.get("m_FileID", 0), orig["m_PathID"])] = over
            ctrl, ct = base, base_ct
    controller = ct.get("m_Controller") or {}
    machines = controller.get("m_StateMachineArray") or []
    if not machines:
        return None
    sm = machines[0]["data"]
    states = sm.get("m_StateConstantArray") or []
    clips = ct.get("m_AnimationClips") or []
    values = (controller.get("m_Values") or {}).get("data", {}).get("m_ValueArray", [])
    # Animator.StringToHash("isOpen"); condition mode 1 = If(true), 2 = IfNot. Find the bool
    # parameter the state transitions use (a controller may carry other bools, e.g. isMoving).
    event_ids = set()
    for s in states:
        for t in s["data"].get("m_TransitionConstantArray", []):
            for c in t["data"].get("m_ConditionConstantArray", []):
                event_ids.add(c["data"]["m_EventID"])
    is_open_id = None
    for v in values:
        if v["m_ID"] in event_ids and v.get("m_Type") == 4:
            is_open_id = v["m_ID"]
            break
    if is_open_id is None:
        return None

    def clip_of(state):
        d = state["data"]
        trees = d.get("m_BlendTreeConstantArray") or []
        if not trees:
            return None
        nodes = trees[0]["data"].get("m_NodeArray") or []
        if not nodes:
            return None
        node = nodes[0]["data"]
        clip_id = node.get("m_ClipID", -1)
        if clip_id < 0 or clip_id >= len(clips):
            return None
        speed = d.get("m_Speed", 1.0)
        if speed == 0:
            return None
        clip_ref = clips[clip_id]
        override = clip_overrides.get(
            (clip_ref.get("m_FileID", 0), clip_ref.get("m_PathID"))
        )
        reader = ex.pptr(ctrl, override or clip_ref).deref()
        length = reader.read_typetree().get("m_MuscleClip", {}).get("m_StopTime", 0.0)
        return {
            "reader": reader,
            "duration": length / abs(speed),
            "reverse": speed < 0,
            "speed": speed,
            "clip_duration": length,
        }

    def transition_duration(state, want_open):
        mode = 1 if want_open else 2
        for t in state["data"].get("m_TransitionConstantArray", []):
            td = t["data"]
            for c in td.get("m_ConditionConstantArray", []):
                cd = c["data"]
                if cd["m_EventID"] == is_open_id and cd["m_ConditionMode"] == mode:
                    if td.get("m_HasFixedDuration", True):
                        return td.get("m_TransitionDuration", 0.0)
                    return 0.0
        return 0.0

    # The closed rest state is the one whose isOpen=true transition leads to the open state.
    # (The machine's default state is not always the closed one: the gate, bulk and prison
    # controllers default to the state that plays the opening clip.)
    closed_index = None
    open_index = None
    for i, s in enumerate(states):
        for t in s["data"].get("m_TransitionConstantArray", []):
            td = t["data"]
            for c in td.get("m_ConditionConstantArray", []):
                cd = c["data"]
                if cd["m_EventID"] == is_open_id and cd["m_ConditionMode"] == 1:
                    dest = td["m_DestinationState"]
                    if dest < len(states) and dest != i:
                        closed_index, open_index = i, dest
    if closed_index is None:
        return None
    closed_state = states[closed_index]
    open_state = states[open_index]
    closed = clip_of(closed_state)
    opened = clip_of(open_state)
    if closed is None or opened is None:
        return None
    open_time = opened["duration"] + transition_duration(closed_state, True)
    close_time = closed["duration"] + transition_duration(open_state, False)
    # Read panel travel from the clip that plays closed -> open in forward time: the open
    # state's clip when it plays forward, otherwise the closed state's clip (which then plays
    # open -> closed forward, so its start -> stop delta is negated below).
    if not opened["reverse"]:
        panels = _panels(ex, owner, opened["reader"], anim_go, root_go, with_rotation)
    else:
        panels = _panels(ex, owner, closed["reader"], anim_go, root_go, with_rotation)
        for p in panels:
            if "delta" in p:
                p["delta"] = [-v for v in p["delta"]]
            if "rotation" in p:
                p["rotation"] = _qconj(p["rotation"])
            if "center" in p:
                p["center"] = [-v for v in p["center"]]
    state = _state_panels(ex, owner, tree, root_go, panels)
    return {
        "open_time": open_time,
        "close_time": close_time,
        "open_reverse": opened["reverse"],
        "close_reverse": closed["reverse"],
        "compiled_curves": {
            "open": {"clip_duration": opened["clip_duration"], "speed": opened["speed"],
                     "transition_duration": transition_duration(closed_state, True),
                     "bindings": _compiled_transform_curves(
                         opened["reader"], anim_go, root_go, with_authored)},
            "close": {"clip_duration": closed["clip_duration"], "speed": closed["speed"],
                      "transition_duration": transition_duration(open_state, False),
                      "bindings": _compiled_transform_curves(
                          closed["reader"], anim_go, root_go, with_authored)},
        },
        "panels": panels,
        "state": state,
    }
