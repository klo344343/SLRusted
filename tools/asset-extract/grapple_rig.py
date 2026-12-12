"""Local numeric inputs for the SCP-953 grapple physics model (no meshes or clips).

Run with the existing UnityPy environment:
  python -I -B grapple_rig.py SCPSL_Data output.json
Parent and component ids are resolved *as Transform ids*, not GameObject ids.
The attacker's attachment includes its parent path, never a recorded gameplay pose.
"""
import json
import math
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from extract import Extractor


SIM = "PlayerRoles.PlayableScps.Scp953.Scp953GrapplePhysicsSimulator"
POUNCE = "PlayerRoles.PlayableScps.Scp953.Animations.PounceAnimation"


def field(t, name):
    return t[f"<{name}>k__BackingField"]


def ts(node):
    return {"name": node.m_GameObject.read().m_Name, "id": node.object_reader.path_id,
            "pos": [node.m_LocalPosition.x, node.m_LocalPosition.y, node.m_LocalPosition.z],
            "rot": [node.m_LocalRotation.x, node.m_LocalRotation.y, node.m_LocalRotation.z,
                    node.m_LocalRotation.w],
            "scale": [node.m_LocalScale.x, node.m_LocalScale.y, node.m_LocalScale.z]}


def chain(node):
    path, seen = [], set()
    while node:
        record = ts(node)
        if record["id"] in seen:
            raise ValueError("cyclic transform hierarchy")
        path.append(record)
        seen.add(record["id"])
        node = node.m_Father.read() if node.m_Father.m_PathID else None
    return path[::-1]


def extract(data):
    ex = Extractor(data)
    env = ex.load("resources.assets")
    items = {SIM: [], POUNCE: []}
    for _, obj, script in ex.monobehaviours(env, set(items)):
        items[script].append(obj)
    if len(items[SIM]) != 1 or not items[POUNCE]:
        raise ValueError(f"simulator={len(items[SIM])}, pounce={len(items[POUNCE])}")
    sim = items[SIM][0]
    tree = ex.typetree(sim, SIM)
    go = ex.game_object(sim)
    rigroot = next(ref.read() for ref in go.m_Components if ref.deref().type.name == "Transform")
    out = {"format": "sl-scp953-rig-v2", "unity": ex.unity_version,
           "nodes": [], "components": [], "materials": {}, "pounce_attachments": []}
    specific = {"Rigidbody", "BoxCollider", "CapsuleCollider", "SphereCollider", "ConfigurableJoint"}
    for obj in items[POUNCE]:
        a = field(ex.typetree(obj, POUNCE), "RootAttachmentPoint")
        if a["m_PathID"]:
            out["pounce_attachments"].append(chain(ex.pptr(obj, a).read()))
    def visit(tr, parent):
        nd = ts(tr)
        nd["parent"] = parent
        out["nodes"].append(nd)
        for ref in tr.m_GameObject.read().m_Components:
            ob = ref.deref()
            kind = ob.type.name
            if kind not in specific:
                continue
            t = ob.read_typetree()
            ignored = {"m_GameObject", "m_ObjectHideFlags", "m_CorrespondingSourceObject",
                       "m_PrefabInstance", "m_PrefabAsset", "m_Name", "m_EditorClassIdentifier"}
            numeric = {k: v for k, v in t.items() if k not in ignored and isinstance(v, (int, float, bool, list, dict))}
            out["components"].append({"node": nd["id"], "name": nd["name"], "type": kind,
                                      "id": ob.path_id, "values": numeric})
            material = t.get("m_Material", {})
            if material.get("m_PathID", 0):
                refkey = f"{material['m_FileID']}:{material['m_PathID']}"
                mat = ex.pptr(ob, material).deref().read_typetree()
                out["materials"][refkey] = {k:v for k,v in mat.items() if "riction" in k or "bounc" in k.lower()}
        for child in tr.m_Children:
            visit(child.read(), nd["id"])
    visit(rigroot, None)
    if not out["pounce_attachments"]:
        raise ValueError("no PounceAnimation.RootAttachmentPoint")
    for name in ("RootRigidbody","HandIKPose","VictimPovSource"):
        out[name] = field(tree, name)["m_PathID"]
    for name in ("AllRigidbodies","JointsToLimpify","CollidersToRemovePhysicsMaterials"):
        out[name] = [ref["m_PathID"] for ref in field(tree, name)]
    out["tracked"] = [{"bone":field(t,"Humanoid"),"node":field(t,"Transform")["m_PathID"]}
                      for t in field(tree,"TrackedTransforms")]
    out["dragger"] = {k.split(">")[0].strip("<"):v for k,v in field(tree,"DraggerSettings").items()}
    out["pause_drag"] = tree["_pauseDragging"]
    out["pause_tracking"] = tree["_pauseModelTracking"]
    ids={c["id"] for c in out["components"]}
    if not set(out["AllRigidbodies"] + out["JointsToLimpify"] + out["CollidersToRemovePhysicsMaterials"] + [out["RootRigidbody"]]) <= ids:
        raise ValueError("unresolved component reference")
    nodes={n["id"] for n in out["nodes"]}
    if not set([t["node"] for t in out["tracked"]]+[out["VictimPovSource"],out["HandIKPose"]]) <= nodes:
        raise ValueError("unresolved transform reference")
    return out


def finite_json(value):
    """Unity uses positive infinity for unbreakable joints. JSON has no infinities."""
    if isinstance(value, float) and not math.isfinite(value):
        if math.isnan(value):
            raise ValueError("NaN in rig metadata")
        return "+infinity" if value > 0 else "-infinity"
    if isinstance(value, dict):
        return {k: finite_json(v) for k, v in value.items()}
    if isinstance(value, list):
        return [finite_json(v) for v in value]
    return value


if __name__ == "__main__":
    result=extract(Path(sys.argv[1]))
    Path(sys.argv[2]).write_text(json.dumps(finite_json(result), indent=1, allow_nan=False) + "\n", encoding="utf-8")
    print("nodes:",len(result["nodes"]),"bodies:",len(result["AllRigidbodies"]),
          "tracked:",len(result["tracked"]),"limp joints:",len(result["JointsToLimpify"]),
          "material overrides:",len(result["CollidersToRemovePhysicsMaterials"]))
    for attach in result["pounce_attachments"]:
        print("attachment:", "/".join(t["name"] for t in attach))
