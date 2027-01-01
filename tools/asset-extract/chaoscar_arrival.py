"""Extract the installed Dedicated CI arrival timeline for private local use only."""
import argparse
import hashlib
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from extract import Extractor
from facility import relative_transform
from identities import _transform, _rotate

PLAYER = "PlayerRoles.ChaosCar.ChaosCarAnimPlayer"


def vec(value):
    return [value[k] for k in "xyz"]


def q(value):
    return [value[k] for k in "xyzw"]


def extract(ex):
    env = ex.load("sharedassets2.assets")
    matches = list(ex.monobehaviours(env, {PLAYER}))
    if len(matches) != 1:
        raise ValueError("ambiguous authored ChaosCarAnimPlayer")
    _, player, script = matches[0]
    tree = ex.typetree(player, script)
    receiver = ex.pptr(player, tree["_receiver"]).deref()
    rt = ex.typetree(receiver, "PlayerRoles.ChaosCar.ChaosCarDataReceiver")
    effects = ex.pptr(receiver, rt["_effects"]).deref()
    et = ex.typetree(effects, "PlayerRoles.ChaosCar.ChaosCarEffects")
    car = ex.game_object(receiver)
    killer = ex.pptr(effects, et["_frontBumperKiller"]).read()
    kt = _transform(killer)
    car_transform = _transform(car)
    if kt.m_Father.m_PathID != car_transform.object_reader.path_id:
        raise ValueError("not a directly authored receiver child")
    components = [c.component.deref() for c in killer.m_Component]
    boxes = [c for c in components if c.type.name == "BoxCollider"]
    pits = [c for c in components if c.type.name == "MonoBehaviour" and
            ex.script_name(c) == "PitKiller" and c.get_raw_data()[12] == 1]
    if len(boxes) != 1 or len(pits) != 1:
        raise ValueError("missing authored trigger or PitKiller")
    box = boxes[0].read_typetree()
    if not box["m_IsTrigger"] or not box["m_Enabled"]:
        raise ValueError("inactive collision geometry")
    parent = car_transform.m_Father
    root = parent.read()
    while root.m_Father.m_PathID:
        root = root.m_Father.read()
    room = root.m_GameObject.read()
    parent_pose = relative_transform(ex, player, {"m_FileID": parent.m_FileID, "m_PathID": parent.m_PathID}, room)
    kscale = [kt.m_LocalScale.x, kt.m_LocalScale.y, kt.m_LocalScale.z]
    kpos = [kt.m_LocalPosition.x, kt.m_LocalPosition.y, kt.m_LocalPosition.z]
    krot = [kt.m_LocalRotation.x, kt.m_LocalRotation.y, kt.m_LocalRotation.z, kt.m_LocalRotation.w]
    offset = _rotate(krot, [a*b for a,b in zip(kscale, vec(box["m_Center"]))])
    center = [a+b for a,b in zip(kpos, offset)]
    half = [abs(a*b)*0.5 for a,b in zip(kscale, vec(box["m_Size"]))]
    data_obj = ex.pptr(player, tree["_data"]).deref()
    data = ex.typetree(data_obj, "PlayerRoles.ChaosCar.ChaosCarAnimationData")
    frames = [{"position": vec(f["<Pose>k__BackingField"]["position"]),
               "rotation": q(f["<Pose>k__BackingField"]["rotation"])}
              for f in data["<Frames>k__BackingField"]]
    return {"room_prefab": room.m_Name, "parent_position": parent_pose["local_position"],
            "parent_rotation": parent_pose["local_rotation"], "bumper_center": center,
            "bumper_half": half, "bumper_rotation": krot,
            "speed_threshold": et["_speedKillThld"], "frames": frames}


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("data_dir", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    data = extract(Extractor(args.data_dir))
    with args.output.open("x", encoding="utf-8") as file:
        json.dump(data, file, allow_nan=False, separators=(",", ":"))
    print(f"authored frames: {len(data['frames'])}; source SHA256: {sha(args.data_dir/'sharedassets2.assets')}; DLL: {sha(args.data_dir/'Managed'/'Northwood.SCPSL.dll')}; output: {sha(args.output)}")


if __name__ == "__main__":
    main()
