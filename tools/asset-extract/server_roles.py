"""`ServerRoles` on the player prefab: the badge colours (`NamedColors`) and its other plain fields.

Writes server_roles.json:
  {"prefab", "file", "asset_id",
   "named_colors": [{"name", "color_hex", "restricted", "speaking_override"}],  # serialized order
   "current_color": {same shape},
   "fields": {C# field name: value}}  # every other plain serialized field, e.g. GlobalBadge
`speaking_override` is the private `NamedColor._speakingOverride` ("" when unset: `SpeakingColor`
then falls back to `ColorHex`).
"""

from __future__ import annotations

SCRIPT_SERVER_ROLES = "ServerRoles"
SCRIPT_IDENTITY = "Mirror.NetworkIdentity"
# Serialized C# bools come out of the type tree as 0/1.
BOOL_FIELDS = {"HideFromPlayerList"}


def _field(d: dict, name: str):
    # 6000.4 typetrees may name auto-property backing fields directly.
    if name in d:
        return d[name]
    return d[f"<{name}>k__BackingField"]


def _named_color(c: dict) -> dict:
    """`ServerRoles.NamedColor`."""
    return {
        "name": _field(c, "Name"),
        "color_hex": _field(c, "ColorHex"),
        "restricted": bool(_field(c, "Restricted")),
        "speaking_override": _field(c, "_speakingOverride"),
    }


def _plain(v) -> bool:
    return isinstance(v, (bool, int, float, str))


def extract_server_roles(ex, prefab_files: list[str]) -> dict:
    found = list(ex.monobehaviours(ex.load(*prefab_files), {SCRIPT_SERVER_ROLES}))
    if len(found) != 1:
        raise RuntimeError(f"expected one ServerRoles (player prefab), found {len(found)}")
    sf, obj, script = found[0]
    tree = ex.typetree(obj, script)
    if tree is None:
        raise RuntimeError("ServerRoles type tree could not be generated")
    go = ex.game_object(obj)
    asset_id = None
    for comp in go.m_Component if go is not None else []:
        reader = comp.component.deref()
        if reader.type.name == "MonoBehaviour" and ex.script_name(reader) == SCRIPT_IDENTITY:
            asset_id = (ex.typetree(reader, SCRIPT_IDENTITY) or {}).get("_assetId")
    fields = {
        k: bool(v) if k in BOOL_FIELDS else v
        for k, v in tree.items()
        if not k.startswith("m_") and k not in ("NamedColors", "CurrentColor") and _plain(v)
    }
    # 15.0 moved the colour list from ServerRoles into the ServerRoleColors
    # ScriptableObject (FastResourcesDatabase.GetFirst<ServerRoleColors>()).
    named_colors = None
    for key in ("NamedColors", "<NamedColors>k__BackingField"):
        if key in tree:
            named_colors = tree[key]
            break
    if named_colors is None:
        for _, colors_obj, colors_script in ex.monobehaviours(
            ex.load(*prefab_files), {"ServerRoleColors"}
        ):
            colors_tree = ex.typetree(colors_obj, colors_script)
            if colors_tree is not None:
                named_colors = _field(colors_tree, "Entries")
                break
    if named_colors is None:
        raise RuntimeError("ServerRoles named colours not found (ServerRoles or ServerRoleColors)")
    return {
        "prefab": go.m_Name if go is not None else None,
        "file": sf.name,
        "asset_id": asset_id,
        "named_colors": [_named_color(c) for c in named_colors],
        "current_color": _named_color(_field(tree, "CurrentColor")),
        "fields": fields,
    }
