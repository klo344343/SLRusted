"""SCP-953 disguise registry (`Scp953DisguiseRegistry.All`): every
`Scp953DisguiseBase` asset in FastResourcesDatabase order (the wire index).

Writes disguises.json:
  disguises  one entry per asset, in registry order:
               script, name, target_role (-1 = reveal form),
               essence_cost, min_essence_requirement, is_default_option,
               unlockable (MilitaryDisguise: unlocks when a wave spawns its role),
               movement_package (StandardScpDisguise serialized speeds, else null:
                 human role disguises derive theirs from the target role module),
               slowdown_speed_multiplier (Scp106Disguise, else null)
"""

from __future__ import annotations

SCRIPT_FAST_RESOURCES = "FastResources.FastResourcesDatabase"
DISGUISE_BASE_TYPE = "PlayerRoles.PlayableScps.Scp953.Disguises.Scp953DisguiseBase"


def _backing(tree: dict, name: str):
    return tree.get(f"<{name}>k__BackingField", tree.get(name))


def extract_disguises(ex) -> dict:
    env = ex.load("resources.assets")
    found = [
        (obj, ex.typetree(obj, script))
        for _, obj, script in ex.monobehaviours(env, {SCRIPT_FAST_RESOURCES})
    ]
    if len(found) != 1:
        raise RuntimeError(f"expected one FastResourcesDatabase, found {len(found)}")
    db_obj, db = found[0]
    pair = next(
        p
        for p in db["_resources"]
        if p["TypeName"].split(",")[0].strip() == DISGUISE_BASE_TYPE
    )
    disguises = []
    for ref in pair["Resources"]:
        reader = ex.pptr(db_obj, ref).deref()
        script = ex.script_name(reader)
        tree = ex.typetree(reader, script) or {}
        package = _backing(tree, "MovementPackage") or {}
        disguises.append(
            {
                "script": script,
                "name": tree.get("m_Name", ""),
                "target_role": _backing(tree, "TargetRole"),
                "essence_cost": _backing(tree, "EssenceCost"),
                "min_essence_requirement": _backing(tree, "MinEssenceRequirement"),
                "is_default_option": bool(tree.get("_isDefaultOption", 0)),
                "unlockable": script.endswith("Scp953MilitaryDisguise"),
                "movement_package": {
                    "sneak_speed": _backing(package, "SneakSpeed"),
                    "walk_speed": _backing(package, "WalkSpeed"),
                    "sprint_speed": _backing(package, "SprintSpeed"),
                    "jump_speed": _backing(package, "JumpSpeed"),
                    "stamina_usage_override": _backing(package, "StaminaUsageOverride"),
                }
                if package
                else None,
                "slowdown_speed_multiplier": tree.get("_slowdownSpeedMultiplier"),
            }
        )
    return {"disguises": disguises}
