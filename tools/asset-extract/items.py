"""Extracts the item templates registered in FastResourcesDatabase (InventoryItemLoader's source).

Layout of items.json (consumed by crates/sl-world and crates/sl-game):
  items  one entry per ItemBase prefab, in database order:
           item_type, script, prefab, category, tier_flags,
           fields         scalar (and scalar list) serialized fields of the item script,
           pickup         the PickupDropModel prefab, including CollisionDetectionPickup sound ranges
           deterioration  for Jailbird: damage and charge wear-state AnimationCurves
           subcomponents  for non-firearm ModularAutosyncItems (MicroHID): AllSubcomponents in sync-id order
           firearm        for firearms (including ParticleDisruptor): AllSubcomponents in sync-id order,
                          EventManagerModule animation events (with full UnityEvent arguments and target),
                          and the root ServerSideAnimator's AnimatorController layers/states/transitions
           throwable      for ThrowableItems (and SnowballItem): thrown projectile prefab, fuse, throw
                          settings, cooked settings (Snowball), physics, collision mask and
          effect/damage curves

Weights that are computed in code (constants, firearms, ammo, keycards) are resolved elsewhere;
see tools/schema-extract (item_weights) and the oracle item dump.
"""

from __future__ import annotations

import ctypes
import struct

SCRIPT_FAST_RESOURCES = "FastResources.FastResourcesDatabase"
ITEM_BASE_TYPE_NAME = "InventorySystem.Items.ItemBase, Assembly-CSharp"
FIREARM_SCRIPTS = {
    "InventorySystem.Items.Firearms.Firearm",
    "InventorySystem.Items.Firearms.ParticleDisruptor",
}


def _i32(value: int) -> int:
    return ctypes.c_int32(value).value


def item_prefabs(ex):
    env = ex.load("resources.assets")
    found = [(obj, ex.typetree(obj, script)) for _, obj, script in ex.monobehaviours(env, {SCRIPT_FAST_RESOURCES})]
    if len(found) != 1:
        raise RuntimeError(f"expected one FastResourcesDatabase, found {len(found)}")
    db_obj, db = found[0]
    # 15.0 moved ItemBase into Northwood.SCPSL; match the type name without
    # the assembly part so both layouts resolve.
    pair = next(
        (
            p
            for p in db["_resources"]
            if p["TypeName"] == ITEM_BASE_TYPE_NAME
            or p["TypeName"].split(",")[0].strip() == "InventorySystem.Items.ItemBase"
        ),
        None,
    )
    if pair is None:
        raise RuntimeError("FastResourcesDatabase has no ItemBase entry")

    for ref in pair["Resources"]:
        reader = ex.pptr(db_obj, ref).deref()
        script = ex.script_name(reader)
        yield reader, script, ex.typetree(reader, script)


def extract_items(ex) -> dict:
    items = []
    for reader, script, tree in item_prefabs(ex):
        go = reader.read().m_GameObject.read()
        is_firearm = script in FIREARM_SCRIPTS
        has_subcomponents = bool(tree.get("<AllSubcomponents>k__BackingField"))
        items.append({
            "item_type": tree["ItemTypeId"],
            "script": script,
            "scp914": _scp914(ex, go),
            "prefab": go.m_Name,
            "category": tree["Category"],
            "radio_ranges": _plain(tree.get("Ranges")) if script.endswith(".RadioItem") else None,
            "armor_ammo_limits": _plain(tree.get("AmmoLimits")) if script.endswith(".BodyArmor") else None,
            "armor_category_limits": _plain(tree.get("CategoryLimits")) if script.endswith(".BodyArmor") else None,
            "heal_curve": _curve(tree.get("_healProgress")),
            "deterioration": _deterioration(tree.get("_deterioration")),
            # 15.0 renamed ItemBase.TierFlags to _itemFlags (ItemFlags enum,
            # serialized as {"NumericalValue": n}).
            "tier_flags": (
                (lambda v: v["NumericalValue"] if isinstance(v, dict) else v)(
                    tree.get("TierFlags", tree.get("_itemFlags", 0))
                )
            ),
            "fields": {k: v for k, v in tree.items() if _is_scalar_field(k, v)},
            "pickup": _pickup(ex, reader, tree.get("PickupDropModel")),
            "throw_torque": _plain(tree.get("ThrowSettings")),
            "keycard_extra_weight": _keycard_extra_weight(ex, reader, tree.get("<KeycardGfx>k__BackingField")),
            "keycard_details": _keycard_details(ex, reader, tree.get("<Details>k__BackingField"), tree.get("<KeycardGfx>k__BackingField")),
            "subcomponents": _subcomponents(ex, reader, tree)[0] if has_subcomponents and not is_firearm else None,
            "firearm": _firearm(ex, reader, go, tree) if is_firearm else None,
            "throwable": _throwable(ex, reader, tree) if _has_pptr(tree.get("Projectile")) else None,
        })
    return {"items": items}


def _has_pptr(ref) -> bool:
    return isinstance(ref, dict) and bool(ref.get("m_PathID"))


def _scp914(ex, go):
    """Scp914Upgrader.TryGetProcessor uses the registered item's root component."""
    for component in go.m_Component:
        reader = component.component.deref()
        if reader.type.name != "MonoBehaviour":
            continue
        script = ex.script_name(reader)
        if script.startswith("Scp914.Processors."):
            return {"script": script, "fields": _plain(ex.typetree(reader, script) or {})}
    return None


def _curve(value):
    if not value or "m_Curve" not in value:
        return None

    def number(v):
        if isinstance(v, float) and v in (float("inf"), -float("inf")):
            return "Infinity" if v > 0 else "-Infinity"
        return v

    return {
        "keys": [
            {k: number(key[k]) for k in ("time", "value", "inSlope", "outSlope", "weightedMode", "inWeight", "outWeight")}
            for key in value["m_Curve"]
        ],
        "pre_infinity": value["m_PreInfinity"],
        "post_infinity": value["m_PostInfinity"],
    }


def _deterioration(value: dict | None) -> dict | None:
    """`JailbirdDeteriorationTracker`: damage and charge wear-state AnimationCurves."""
    if not value:
        return None
    return {
        "damage_to_wear_state": _curve(value.get("_damageToWearState")),
        "charges_to_wear_state": _curve(value.get("_chargesToWearState")),
    }


def _deref_safe(ex, owner, ref: dict | None):
    if not _has_pptr(ref):
        return None
    try:
        return ex.pptr(owner, ref).deref()
    except Exception:  # noqa: BLE001 - pointers into unloaded external files are ignored
        return None


def _audio_clip(ex, owner, ref: dict | None, clip_translations: dict[int, int] | None = None) -> dict | None:
    r = _deref_safe(ex, owner, ref)
    if r is None or r.type.name != "AudioClip":
        return None
    t = r.read_typetree()
    out = {"path_id": r.path_id, "name": t["m_Name"], "length": t["m_Length"]}
    if clip_translations is not None and r.path_id in clip_translations:
        out["translation"] = clip_translations[r.path_id]
    return out


def _plain(v, ex=None, owner=None, clip_translations: dict[int, int] | None = None):
    """Serialized values, preserving AnimationCurves and AudioClip metadata when `ex`/`owner` are given."""
    if isinstance(v, dict):
        if set(v) == {"m_FileID", "m_PathID"}:
            if ex is not None and owner is not None and v["m_PathID"] != 0:
                return _audio_clip(ex, owner, v, clip_translations)
            return None
        if "m_Curve" in v and ex is not None:
            return _curve(v)
        if set(v) == {"m_Bits"}:
            return v["m_Bits"]
        return {
            k: p
            for k, p in ((k, _plain(x, ex, owner, clip_translations)) for k, x in v.items())
            if p is not None and p != {} and not k.startswith("m_")
        }
    if isinstance(v, list):
        return [p for p in (_plain(x, ex, owner, clip_translations) for x in v) if p is not None]
    if isinstance(v, float) and v in (float("inf"), float("-inf")):
        return "Infinity" if v > 0 else "-Infinity"
    return v


def _sub_ref(ex, owner, ref: dict | None, sub_by_path: dict[tuple[str, int], tuple[int, str, int | None]]) -> dict | None:
    if not _has_pptr(ref):
        return None
    r = ex.pptr(owner, ref).deref()
    key = (r.assets_file.name, r.path_id)
    if key in sub_by_path:
        idx, sname, uid = sub_by_path[key]
        return {"index": idx, "script": sname, "id": uid}
    if r.type.name == "MonoBehaviour":
        sname = ex.script_name(r)
        stree = ex.typetree(r, sname) or {}
        return {"index": None, "script": sname, "id": stree.get("<UniqueComponentId>k__BackingField")}
    obj = r.read()
    return {"index": None, "script": r.type.name, "name": getattr(obj, "m_Name", "")}


def _voice_collection(ex, owner, ref: dict | None, clip_translations: dict[int, int]) -> dict | None:
    """`Scp127VoiceLineCollection` ScriptableObject."""
    if not _has_pptr(ref):
        return None
    col_r = ex.pptr(owner, ref).deref()
    col_script = ex.script_name(col_r)
    col_tree = ex.typetree(col_r, col_script) or {}
    return {
        "path_id": col_r.path_id,
        "name": col_tree.get("m_Name", ""),
        "avoid_repetition": bool(col_tree.get("AvoidRepetition")),
        "role_lines": [
            {
                "roles": list(entry.get("Roles") or []),
                "allow_team": bool(entry.get("AllowTeam")),
                "allow_generic": bool(entry.get("AllowGeneric")),
                "lines": [
                    c for c in (_audio_clip(ex, col_r, line, clip_translations) for line in entry.get("Lines") or [])
                    if c is not None
                ],
            }
            for entry in col_tree.get("RoleLines") or []
        ],
        "team_lines": [
            {
                "teams": list(entry.get("Teams") or []),
                "allow_generic": bool(entry.get("AllowGeneric")),
                "lines": [
                    c for c in (_audio_clip(ex, col_r, line, clip_translations) for line in entry.get("Lines") or [])
                    if c is not None
                ],
            }
            for entry in col_tree.get("TeamLines") or []
        ],
        "generic_lines": [
            c for c in (_audio_clip(ex, col_r, line, clip_translations) for line in col_tree.get("GenericLines") or [])
            if c is not None
        ],
    }


def _scp127_voice_database(ex, owner, ref: dict | None) -> tuple[list[dict], dict[int, int]]:
    """`Scp127VoiceLineDatabase`: entries and a `clip.path_id -> Scp127VoiceLinesTranslation` map."""
    if not _has_pptr(ref):
        return [], {}
    db_r = ex.pptr(owner, ref).deref()
    db_tree = ex.typetree(db_r, ex.script_name(db_r)) or {}
    entries = []
    by_clip: dict[int, int] = {}
    for entry in db_tree.get("Entries") or []:
        translation = entry["Translation"]
        clip = _audio_clip(ex, db_r, entry.get("Clip"))
        if clip is not None:
            by_clip[clip["path_id"]] = translation
            clip["translation"] = translation
        timestamps = list(entry.get("SegmentTimestamps") or [])
        line_duration = timestamps[-1] if timestamps else (clip["length"] if clip else 0.0)
        entries.append({
            "translation": translation,
            "clip": clip,
            "segment_timestamps": timestamps,
            "line_duration": line_duration,
        })
    return entries, by_clip


def _explosion_settings(ex, owner, ref: dict | None) -> dict | None:
    """`DisruptorHitregModule._singleShotExplosionSettings` (`ExplosionGrenade` prefab)."""
    if not _has_pptr(ref):
        return None
    proj = _pickup(ex, owner, ref)
    if proj is None:
        return None
    r = ex.pptr(owner, ref).deref()
    fields = ex.typetree(r, proj["script"]) or {}
    for key in ("BlindingMask", "DetectionMask"):
        if key in fields:
            proj["fields"][key] = fields[key]["m_Bits"]
    proj["curves"] = {
        key: _curve(value)
        for key, value in fields.items()
        if isinstance(value, dict) and "m_Curve" in value
    }
    return proj


def _call_object_arg(ex, owner, ref: dict | None, sub_by_path, clip_translations: dict[int, int]):
    if not _has_pptr(ref):
        return None
    r = ex.pptr(owner, ref).deref()
    if r.type.name == "AudioClip":
        return {"kind": "audio_clip", **_audio_clip(ex, owner, ref, clip_translations)}
    if r.type.name == "MonoBehaviour":
        sname = ex.script_name(r)
        if sname.endswith(".Scp127VoiceLineCollection"):
            return {"kind": "voice_collection", **_voice_collection(ex, owner, ref, clip_translations)}
        return {"kind": "component", **_sub_ref(ex, owner, ref, sub_by_path)}
    obj = r.read()
    return {"kind": r.type.name, "path_id": r.path_id, "name": getattr(obj, "m_Name", "")}


def _subcomponents(ex, reader, tree) -> tuple[list[dict], list[dict], int | None]:
    refs = tree.get("<AllSubcomponents>k__BackingField") or []
    root_script = ex.script_name(reader)
    sub_by_path: dict[tuple[str, int], tuple[int, str, int | None]] = {
        (reader.assets_file.name, reader.path_id): (-1, root_script, None)
    }
    decoded = []
    clip_translations: dict[int, int] = {}
    voice_db_entries: list[dict] = []

    for idx, ref in enumerate(refs):
        sub = ex.pptr(reader, ref).deref()
        script = ex.script_name(sub)
        fields = ex.typetree(sub, script) or {}
        uid = fields.get("<UniqueComponentId>k__BackingField")
        sub_by_path[(sub.assets_file.name, sub.path_id)] = (idx, script, uid)
        if script.endswith(".Scp127VoiceLineManagerModule"):
            voice_db_entries, clip_translations = _scp127_voice_database(ex, sub, fields.get("_database"))
        decoded.append((sub, script, fields))

    subcomponents = []
    events = []
    affected_layers = None

    for sub, script, fields in decoded:
        if script.endswith(".EventManagerModule"):
            affected_layers = (fields.get("AffectedLayers") or {}).get("_maskValue")
            for e in fields.get("Events") or []:
                clip = None
                if e["Clip"]["m_PathID"]:
                    c = ex.pptr(sub, e["Clip"]).deref().read()
                    clip = {
                        "name": c.m_Name,
                        "sample_rate": c.m_SampleRate,
                        "length": c.m_MuscleClip.m_StopTime - c.m_MuscleClip.m_StartTime,
                    }
                events.append({
                    "state": e["NameHash"],
                    "frame": e["Frame"],
                    "length_frames": e["LengthFrames"],
                    "clip": clip,
                    "calls": [
                        {
                            "method": call["m_MethodName"],
                            "int": call["m_Arguments"]["m_IntArgument"],
                            "float": call["m_Arguments"]["m_FloatArgument"],
                            "bool": bool(call["m_Arguments"]["m_BoolArgument"]),
                            "string": call["m_Arguments"]["m_StringArgument"],
                            "mode": call["m_Mode"],
                            "target": _sub_ref(ex, sub, call.get("m_Target"), sub_by_path),
                            "object": _call_object_arg(
                                ex, sub, call["m_Arguments"].get("m_ObjectArgument"), sub_by_path, clip_translations
                            ),
                        }
                        for call in e["Action"]["m_PersistentCalls"]["m_Calls"]
                    ],
                })
            subcomponents.append({
                "script": script,
                "fields": {"AffectedLayers": {"_maskValue": affected_layers}} if affected_layers is not None else {},
            })
            continue

        plain = _plain(fields, ex, sub, clip_translations)

        if script.endswith(".ImpactEffectsModule"):
            # TracerPrefab (a component reference): its script, or None without tracers.
            def tracer(settings):
                ref = (settings or {}).get("TracerPrefab")
                if not _has_pptr(ref):
                    return None
                return ex.script_name(ex.pptr(sub, ref).deref())

            plain["<BaseSettings>k__BackingField"]["tracer"] = tracer(fields.get("<BaseSettings>k__BackingField"))
            for o, raw in zip(
                plain["<AttachmentOverrides>k__BackingField"],
                fields.get("<AttachmentOverrides>k__BackingField") or [],
            ):
                o["<Settings>k__BackingField"]["tracer"] = tracer(raw.get("<Settings>k__BackingField"))

        elif script.endswith(".AttachmentDependentHitreg"):
            plain["_primaryHitreg"] = _sub_ref(ex, sub, fields.get("_primaryHitreg"), sub_by_path)
            plain["_overrideHitregs"] = [
                {
                    "_attachment": _sub_ref(ex, sub, o.get("_attachment"), sub_by_path),
                    "_module": _sub_ref(ex, sub, o.get("_module"), sub_by_path),
                }
                for o in fields.get("_overrideHitregs") or []
            ]

        elif script.endswith(".SimpleTriggerModule"):
            plain["<IgnoredBusyModules>k__BackingField"] = [
                r
                for r in (_sub_ref(ex, sub, m, sub_by_path) for m in fields.get("<IgnoredBusyModules>k__BackingField") or [])
                if r is not None
            ]

        elif script.endswith(".ReflexSightAttachment") and _has_pptr(fields.get("TextureOptions")):
            pack = _deref_safe(ex, sub, fields["TextureOptions"])
            if pack is not None:
                pack_tree = ex.typetree(pack, ex.script_name(pack)) or {}
                plain["reticle_count"] = len(pack_tree.get("Reticles") or [])

        elif script.endswith(".DisruptorHitregModule"):
            plain["_singleShotExplosionSettings"] = _explosion_settings(
                ex, sub, fields.get("_singleShotExplosionSettings")
            )

        elif script.endswith(".Scp127VoiceLineManagerModule"):
            plain["_database"] = voice_db_entries

        elif ".Scp127." in script and script.endswith("VoiceTrigger"):
            for k, v in fields.items():
                if k.startswith("m_"):
                    continue
                if _has_pptr(v):
                    plain[k] = _voice_collection(ex, sub, v, clip_translations)
                elif isinstance(v, list) and v and isinstance(v[0], dict) and "Collection" in v[0]:
                    plain[k] = [
                        {
                            **{fk: fv for fk, fv in item.items() if fk != "Collection" and not fk.startswith("m_")},
                            "Collection": _voice_collection(ex, sub, item.get("Collection"), clip_translations),
                        }
                        for item in v
                    ]

        elif script.endswith(".AudioManagerModule") and _has_pptr(fields.get("_audioControllerPrefab")):
            ac = ex.pptr(sub, fields["_audioControllerPrefab"]).deref()
            ac_tree = ex.typetree(ac, ex.script_name(ac)) or {}
            ranges = {}
            for src_field, out_key in (
                ("_windupSource", "windup_range"),
                ("_winddownSource", "winddown_range"),
                ("_firingSource", "firing_range"),
            ):
                if _has_pptr(ac_tree.get(src_field)):
                    src = ex.pptr(ac, ac_tree[src_field]).deref().read_typetree()
                    ranges[out_key] = src.get("MaxDistance")
            plain["emission_ranges"] = ranges

        subcomponents.append({"script": script, "fields": plain})

    return subcomponents, events, affected_layers


def _animator(ex, go) -> dict | None:
    """`Firearm.ServerSideAnimator`: AnimatorController parameters, layers, states and transitions."""
    for comp in go.m_Component:
        cr = comp.component.deref()
        if cr.type.name != "Animator":
            continue
        at = cr.read_typetree()
        ctrl_ref = at.get("m_Controller")
        if not _has_pptr(ctrl_ref):
            return None
        ctrl_r = ex.pptr(cr, ctrl_ref).deref()
        ctrl_t = ctrl_r.read_typetree()
        tos = dict(ctrl_t.get("m_TOS") or [])
        clips = []
        for c_ref in ctrl_t.get("m_AnimationClips") or []:
            c = ex.pptr(ctrl_r, c_ref).deref().read()
            clips.append({
                "name": c.m_Name,
                "sample_rate": c.m_SampleRate,
                "length": c.m_MuscleClip.m_StopTime - c.m_MuscleClip.m_StartTime,
            })

        controller = ctrl_t["m_Controller"]
        values = (controller.get("m_Values") or {}).get("data", {}).get("m_ValueArray") or []
        defaults = (controller.get("m_DefaultValues") or {}).get("data") or {}
        float_defaults = defaults.get("m_FloatValues") or []
        int_defaults = defaults.get("m_IntValues") or []
        bool_defaults = defaults.get("m_BoolValues") or []
        type_names = {1: "float", 3: "int", 4: "bool", 9: "trigger"}

        parameters = []
        for val in values:
            ptype = val["m_Type"]
            pidx = val["m_Index"]
            if ptype == 1:
                default = float_defaults[pidx] if pidx < len(float_defaults) else 0.0
            elif ptype == 3:
                default = int_defaults[pidx] if pidx < len(int_defaults) else 0
            else:
                default = bool(bool_defaults[pidx]) if pidx < len(bool_defaults) else False
            parameters.append({
                "name": tos.get(val["m_ID"], ""),
                "hash": _i32(val["m_ID"]),
                "type": type_names.get(ptype, ptype),
                "default": default,
            })

        def condition(c: dict) -> dict:
            return {
                "mode": c["m_ConditionMode"],
                "param": tos.get(c["m_EventID"], ""),
                "param_hash": _i32(c["m_EventID"]),
                "threshold": c["m_EventThreshold"],
            }

        def transition(tr: dict) -> dict:
            dest = tr["m_DestinationState"]
            return {
                "destination_state": dest,
                "is_exit": dest >= 30000,
                "has_exit_time": bool(tr.get("m_HasExitTime")),
                "exit_time": tr.get("m_ExitTime", 0.0),
                "has_fixed_duration": bool(tr.get("m_HasFixedDuration")),
                "duration": tr.get("m_TransitionDuration", 0.0),
                "offset": tr.get("m_TransitionOffset", 0.0),
                "interruption_source": tr.get("m_InterruptionSource", 0),
                "ordered_interruption": bool(tr.get("m_OrderedInterruption")),
                "can_transition_to_self": bool(tr.get("m_CanTransitionToSelf")),
                "conditions": [condition(cw["data"]) for cw in tr.get("m_ConditionConstantArray") or []],
            }

        sms = [smw["data"] for smw in controller.get("m_StateMachineArray") or []]
        layers = []
        for li, lw in enumerate(controller.get("m_LayerArray") or []):
            lyr = lw["data"]
            sm_idx = lyr["m_StateMachineIndex"]
            sm = sms[sm_idx] if sm_idx < len(sms) else {}
            states = []
            for si, stw in enumerate(sm.get("m_StateConstantArray") or []):
                stc = stw["data"]
                clip = None
                bts = stc.get("m_BlendTreeConstantArray") or []
                if len(bts) == 1:
                    nodes = bts[0]["data"].get("m_NodeArray") or []
                    if len(nodes) == 1:
                        clip_id = nodes[0]["data"].get("m_ClipID", 0xFFFFFFFF)
                        if 0 <= clip_id < len(clips):
                            clip = clips[clip_id]
                speed_param_id = stc.get("m_SpeedParamID") or 0
                states.append({
                    "index": si,
                    "name": tos.get(stc["m_NameID"], ""),
                    "hash": _i32(stc["m_NameID"]),
                    "tag": tos.get(stc["m_TagID"], "") if stc.get("m_TagID") else "",
                    "speed": stc.get("m_Speed", 1.0),
                    "speed_param": tos.get(speed_param_id) if speed_param_id else None,
                    "speed_param_hash": _i32(speed_param_id) if speed_param_id else None,
                    "loop": bool(stc.get("m_Loop")),
                    "write_default_values": bool(stc.get("m_WriteDefaultValues", True)),
                    "clip": clip,
                    "transitions": [transition(trw["data"]) for trw in stc.get("m_TransitionConstantArray") or []],
                })
            entry_transitions = [
                {
                    "destination_state": trw["data"]["m_Destination"],
                    "conditions": [condition(cw["data"]) for cw in trw["data"].get("m_ConditionConstantArray") or []],
                }
                for selw in sm.get("m_SelectorStateConstantArray") or []
                if selw["data"].get("m_IsEntry")
                for trw in selw["data"].get("m_TransitionConstantArray") or []
            ]
            layers.append({
                "index": li,
                "name": tos.get(lyr["m_Binding"], ""),
                "default_weight": lyr.get("m_DefaultWeight", 0.0),
                "blending_mode": lyr.get("m_LayerBlendingMode", 0),
                "default_state": sm.get("m_DefaultState", 0),
                "states": states,
                "any_state_transitions": [transition(trw["data"]) for trw in sm.get("m_AnyStateTransitionConstantArray") or []],
                "entry_transitions": entry_transitions,
            })

        return {
            "name": ctrl_t["m_Name"],
            "parameters": parameters,
            "layers": layers,
        }
    return None


def _worldmodel(ex, owner, ref: dict | None) -> dict | None:
    """`Firearm.WorldModel`: worldmodel barrel tip pose (in worldmodel root space) and any
    `DisruptorWorldmodelActionExtension` settings."""
    wm = _deref_safe(owner=owner, ex=ex, ref=ref)
    if wm is None:
        return None
    from identities import _mul, _qmul, _rotate, _trs

    root_go = wm.read().m_GameObject.read()
    action_ext = None
    barrel_tip = None

    def walk(go, matrix, rotation):
        nonlocal action_ext, barrel_tip
        transform = None
        for comp in go.m_Component:
            r = comp.component.deref()
            if r.type.name in ("Transform", "RectTransform"):
                transform = r.read()
            elif r.type.name == "MonoBehaviour":
                s = ex.script_name(r)
                if s.endswith(".DisruptorWorldmodelActionExtension"):
                    t = ex.typetree(r, s) or {}
                    action_ext = {k: v for k, v in t.items() if _is_scalar_field(k, v)}
                elif s.endswith(".BarrelTipExtension"):
                    t = ex.typetree(r, s) or {}
                    off = t.get("_baselineOffset") or {"x": 0.0, "y": 0.0, "z": 0.0}
                    ldir = t.get("_localDirection") or {"x": 0.0, "y": 0.0, "z": 1.0}
                    px, py, pz = off["x"] * 0.001, off["y"] * 0.001, off["z"] * 0.001
                    local_pos = [
                        matrix[0][0] * px + matrix[0][1] * py + matrix[0][2] * pz + matrix[0][3],
                        matrix[1][0] * px + matrix[1][1] * py + matrix[1][2] * pz + matrix[1][3],
                        matrix[2][0] * px + matrix[2][1] * py + matrix[2][2] * pz + matrix[2][3],
                    ]
                    dx, dy, dz = _rotate(rotation, [ldir["x"], ldir["y"], ldir["z"]])
                    norm = (dx * dx + dy * dy + dz * dz) ** 0.5 or 1.0
                    barrel_tip = {
                        "local_position": local_pos,
                        "local_direction": [dx / norm, dy / norm, dz / norm],
                        "baseline_offset": [off["x"], off["y"], off["z"]],
                    }
        if transform is not None:
            for child_ptr in transform.m_Children:
                child = child_ptr.read()
                child_go = child.m_GameObject.read()
                q = child.m_LocalRotation
                walk(child_go, _mul(matrix, _trs(child)), _qmul(rotation, [q.x, q.y, q.z, q.w]))

    identity_matrix = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]
    walk(root_go, identity_matrix, [0.0, 0.0, 0.0, 1.0])
    if action_ext is None and barrel_tip is None:
        return None
    return {"action_extension": action_ext, "barrel_tip": barrel_tip}


def _firearm(ex, reader, go, tree) -> dict:
    subcomponents, events, affected_layers = _subcomponents(ex, reader, tree)
    return {
        "subcomponents": subcomponents,
        "events": events,
        "affected_layers": affected_layers,
        "animator": _animator(ex, go),
        "worldmodel": _worldmodel(ex, reader, tree.get("<WorldModel>k__BackingField")),
    }


def _is_scalar_field(key: str, value) -> bool:
    if key.startswith("m_") or key in ("ItemTypeId", "Category", "TierFlags"):
        return False
    if isinstance(value, list):
        return all(isinstance(v, (bool, int, float, str)) for v in value)
    return isinstance(value, (bool, int, float, str))


def _pickup(ex, owner, ref: dict | None) -> dict | None:
    if not _has_pptr(ref):
        return None
    reader = ex.pptr(owner, ref).deref()
    go = reader.read().m_GameObject.read()
    asset_id = None
    for comp in go.m_Component:
        r = comp.component.deref()
        if r.type.name == "MonoBehaviour" and ex.script_name(r) == "Mirror.NetworkIdentity":
            asset_id = ex.typetree(r, "Mirror.NetworkIdentity")["_assetId"]
    tree = ex.typetree(reader, ex.script_name(reader))
    fields = {k: v for k, v in tree.items() if _is_scalar_field(k, v)}
    if ex.script_name(reader) == "InventorySystem.Items.Usables.Scp244.Scp244DeployablePickup":
        fields["_growSpeedOverLifetime"] = _curve(tree["_growSpeedOverLifetime"])
    out = {
        "script": ex.script_name(reader),
        "prefab": go.m_Name,
        "asset_id": asset_id,
        "fields": fields,
        "physics": _rigidbody(ex, go),
    }
    if "_soundsOverVelocity" in tree:
        # Presence identifies CollisionDetectionPickup even when it has no configured sounds.
        # GetRangeOfCollisionVelocity passes the squared speed into TryPlaySound unchanged.
        out["collision_sounds"] = [
            {"min_speed_squared": sound["_minimalVelocity"], "range": sound["_maxRange"]}
            for sound in tree["_soundsOverVelocity"]
        ]
    return out


def _rigidbody(ex, go) -> dict:
    """The server simulates a pickup as a sphere: the Rigidbody's mass and damping, and from the
    first collider of the object or its children its world-scaled radius (a box's smallest scaled
    half extent), layer and physic material."""
    out = {
        "mass": 1.0,
        "linear_damping": 0.0,
        "angular_damping": 0.05,
        "radius": 0.1,
        "bounciness": 0.0,
        "dynamic_friction": 0.6,
        "layer": go.m_Layer,
        "root_layer": go.m_Layer,
    }
    found = False

    def walk(g, scale: tuple[float, float, float]):
        nonlocal found
        transform = None
        cur_scale = scale
        for comp in g.m_Component:
            r = comp.component.deref()
            if r.type.name in ("Transform", "RectTransform"):
                transform = r.read()
                s = transform.m_LocalScale
                cur_scale = (scale[0] * abs(s.x), scale[1] * abs(s.y), scale[2] * abs(s.z))
        for comp in g.m_Component:
            r = comp.component.deref()
            kind = r.type.name
            if kind == "Rigidbody":
                body = r.read_typetree()
                out["mass"] = body.get("m_Mass", 1.0)
                out["linear_damping"] = body.get("m_LinearDamping", body.get("m_Drag", 0.0))
                out["angular_damping"] = body.get("m_AngularDamping", body.get("m_AngularDrag", 0.05))
            elif kind in ("SphereCollider", "CapsuleCollider", "BoxCollider") and not found:
                collider = r.read_typetree()
                if collider.get("m_IsTrigger"):
                    continue
                found = True
                out["layer"] = g.m_Layer
                if kind == "BoxCollider":
                    size = collider["m_Size"]
                    out["radius"] = min(
                        abs(size["x"]) * cur_scale[0],
                        abs(size["y"]) * cur_scale[1],
                        abs(size["z"]) * cur_scale[2],
                    ) / 2
                elif kind == "SphereCollider":
                    out["radius"] = abs(collider["m_Radius"]) * max(cur_scale)
                else:
                    radial = [cur_scale[i] for i in range(3) if i != collider.get("m_Direction", 1)]
                    out["radius"] = abs(collider["m_Radius"]) * max(radial)
                material = collider.get("m_Material")
                if material and material["m_PathID"]:
                    m = ex.pptr(r, material).deref().read_typetree()
                    out["bounciness"] = m["m_Bounciness"]
                    out["dynamic_friction"] = m["m_DynamicFriction"]
        if transform is not None:
            for child in transform.m_Children:
                walk(child.read().m_GameObject.read(), cur_scale)

    walk(go, (1.0, 1.0, 1.0))
    return out


def _game_object(ex, owner, ref: dict | None):
    """Dereference a PPtr<GameObject> while tolerating pointers into unloaded files."""
    reader = _deref_safe(ex, owner, ref)
    if reader is None or reader.type.name != "GameObject":
        return None
    try:
        return reader.read()
    except Exception:  # noqa: BLE001 - broken cross-file pointers are skipped
        return None


def _transform(ex, go):
    for comp in go.m_Component:
        try:
            reader = comp.component.deref()
        except Exception:  # noqa: BLE001 - broken component pointers are skipped
            continue
        if reader.type.name in ("Transform", "RectTransform"):
            try:
                return reader.read()
            except Exception:  # noqa: BLE001 - broken transform pointers are skipped
                return None
    return None


def _rigidbody_mass(ex, go) -> float | None:
    for comp in go.m_Component:
        try:
            reader = comp.component.deref()
        except Exception:  # noqa: BLE001 - broken component pointers are skipped
            continue
        if reader.type.name == "Rigidbody":
            return reader.read_typetree().get("m_Mass", 1.0)
    return None


def _destroyed_object(ex, owner, ref: dict | None) -> dict | None:
    """`SingleTrajectoryProjectile._destroyedObject`: the replacement object and the rigidbody
    children the client flings with `TrajPhysics.LastVelocity` after an impact."""
    go = _game_object(ex, owner, ref)
    if go is None:
        return None
    fragments = []
    seen = set()

    def walk(parent):
        transform = _transform(ex, parent)
        if transform is None:
            return
        for child_ref in transform.m_Children:
            path_id = getattr(child_ref, "path_id", None) or id(child_ref)
            if path_id in seen:
                continue
            seen.add(path_id)
            try:
                child = child_ref.read().m_GameObject.read()
            except Exception:  # noqa: BLE001 - broken child pointers are skipped
                continue
            mass = _rigidbody_mass(ex, child)
            if mass is not None:
                fragments.append({"name": child.m_Name, "layer": child.m_Layer, "mass": mass})
            walk(child)

    walk(go)
    return {"name": go.m_Name, "layer": go.m_Layer, "fragments": fragments}


def _sound_clip(ex, owner, ref: dict | None) -> dict | None:
    """The AudioClip referenced by a prefab's AudioSource (for example Snowball's `_bonk`)."""
    reader = _deref_safe(ex, owner, ref)
    if reader is None:
        return None
    try:
        source = reader.read_typetree()
    except Exception:  # noqa: BLE001 - broken component pointers are skipped
        return None
    return _audio_clip(ex, reader, source.get("m_audioClip"))


def _throwable(ex, owner, tree: dict) -> dict | None:
    ref = tree.get("Projectile")
    projectile = _pickup(ex, owner, ref)
    if not projectile or projectile["asset_id"] is None:
        return None
    reader = ex.pptr(owner, ref).deref()
    fields = ex.typetree(reader, projectile["script"])
    for key, value in fields.items():
        if isinstance(value, dict) and set(value) == {"m_Bits"}:
            projectile["fields"][key] = value["m_Bits"]
    projectile["destroyed_object"] = _destroyed_object(ex, reader, fields.get("_destroyedObject"))
    projectile["bonk_clip"] = _sound_clip(ex, reader, fields.get("_bonk"))
    projectile["curves"] = {
        key: _curve(value)
        for key, value in fields.items()
        if isinstance(value, dict) and "m_Curve" in value
    }
    # The world uses a swept sphere for the body: the projectile's own rigidbody and collider.
    projectile.update({
        k: projectile["physics"][k]
        for k in ("radius", "bounciness", "dynamic_friction", "linear_damping", "angular_damping", "layer", "root_layer")
    })
    return {
        "projectile": projectile,
        "weak": _plain(tree["WeakThrowSettings"]),
        "full": _plain(tree["FullThrowSettings"]),
        "cooked": _plain(tree.get("_cookedSettings")),
        "throw_time": tree["ThrowingAnimTime"],
        "cancel_time": tree["CancelAnimTime"],
        "pin_time": tree["_pinPullTime"],
        "remove_time": tree["_postThrownAnimationTime"],
    }


def _keycard_details(ex, owner, refs: list | None, gfx_ref=None) -> list[dict] | None:
    """`KeycardItem.Details`: each detail's script and serialized fields (levels of
    PredefinedPermsDetail give the keycard's door permissions)."""
    if refs is None:
        return None
    details = []
    for ref in refs:
        if not _has_pptr(ref):
            continue
        reader = ex.pptr(owner, ref).deref()
        script = ex.script_name(reader)
        tree = ex.typetree(reader, script) or {}
        fields = {k: v for k, v in tree.items() if _is_scalar_field(k, v)}
        if script.endswith(".CustomRankDetail"):
            fields["rank_count"] = len(tree.get("_options") or [])
        if script.endswith(".CustomWearDetail") and _has_pptr(gfx_ref):
            gfx = ex.pptr(owner, gfx_ref).deref()
            gfx_tree = ex.typetree(gfx, ex.script_name(gfx)) or {}
            fields["variant_count"] = len(gfx_tree.get("<ElementVariants>k__BackingField") or [])
        detail = {"script": script, "fields": fields}
        if script.endswith(".NametagDetail"):
            detail["nametag"] = {
                "prefix": _keycard_words(ex, reader, tree.get("_fallbackPrefix")),
                "role_prefixes": [
                    {
                        "roles": [r for r in (entry.get("Roles") or []) if isinstance(r, int)],
                        "prefix": _keycard_words(ex, reader, entry.get("Prefix")),
                    }
                    for entry in (tree.get("_roleBasedPrefixes") or [])
                    if isinstance(entry, dict)
                ],
                "people": _keycard_words(ex, reader, tree.get("_fakeNamesPeople")),
                "scp914": _keycard_words(ex, reader, tree.get("_fakeNamesScp914")),
            }
        details.append(detail)
    return details


def _keycard_words(ex, owner, ref) -> dict | None:
    """A `KeycardWordsCollection` asset's `m_Name` and `Words` (fake names and prefixes)."""
    if not _has_pptr(ref):
        return None
    reader = ex.pptr(owner, ref).deref()
    tree = ex.typetree(reader, ex.script_name(reader))
    if tree is not None:
        name = tree.get("m_Name") or ""
        words = [w for w in (tree.get("Words") or []) if isinstance(w, str)]
    else:
        # TypeTreeGenerator fails on `KeycardWordsCollection`; the object is a plain
        # `m_Name`, `_ids`, `_lastId`, `_lastSeed`, `Words` layout.
        name, words = _keycard_words_raw(reader.get_raw_data())
    if not words:
        return None
    return {"name": name, "words": words}


def _keycard_words_raw(raw: bytes) -> tuple[str, list[str]]:
    """`m_Name` and the `Words` string array of a `KeycardWordsCollection` MonoBehaviour."""
    def aligned_string(off: int) -> tuple[str, int]:
        (length,) = struct.unpack_from("<i", raw, off)
        off += 4
        text = raw[off : off + length].decode("utf-8", "replace").rstrip("\r\n\x00")
        return text, (off + length + 3) & ~3

    # MonoBehaviour header: m_GameObject PPtr, m_Enabled, m_Script PPtr.
    name, off = aligned_string(28)
    (count,) = struct.unpack_from("<i", raw, off)
    off += 4
    words = []
    for _ in range(max(count, 0)):
        word, off = aligned_string(off)
        words.append(word)
    return name, words


def _keycard_extra_weight(ex, owner, ref: dict | None) -> float | None:
    """`KeycardGfx.ExtraWeight` of a keycard's graphics (keycard weight is 0.01 + this)."""
    if not _has_pptr(ref):
        return None
    reader = ex.pptr(owner, ref).deref()
    return ex.typetree(reader, ex.script_name(reader))["<ExtraWeight>k__BackingField"]
