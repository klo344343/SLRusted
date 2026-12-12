#!/usr/bin/env python3
"""Diff two schema-extract outputs (schema.json from different game versions).

Usage: python3 -I schema_diff.py <a.json> <b.json>
Reports game_version, enum changes (added/removed/renumbered members),
Mirror message changes (id, fields), NetworkBehaviour sync-field changes,
and writer/reader table changes. Reports only; extracted schemas themselves
must never be committed (they are derived from game assemblies).
"""
import json
import pathlib
import sys


def load(path):
    return json.loads(pathlib.Path(path).read_text())


def field_sig(fields):
    return [(f.get("name"), f.get("type")) for f in fields or []]


def main():
    if len(sys.argv) != 3:
        print(__doc__)
        return 2
    a, b = load(sys.argv[1]), load(sys.argv[2])
    print(f"# schema diff: {a.get('game_version')} -> {b.get('game_version')}")

    # Enums: {name: {member: value}} or list forms; normalize defensively.
    def enums(doc):
        out = {}
        raw = doc.get("enums") or {}
        items = raw.items() if isinstance(raw, dict) else [(e.get("name"), e) for e in raw]
        for name, val in items:
            members = {}
            if isinstance(val, dict) and isinstance(val.get("values"), list):
                members = {m.get("name"): m.get("value") for m in val["values"]}
            elif isinstance(val, dict):
                members = dict(val)
            elif isinstance(val, list):
                for i, m in enumerate(val):
                    if isinstance(m, dict):
                        members[m.get("name")] = m.get("value", i)
                    else:
                        members[str(m)] = i
            out[name] = members
        return out

    ea, eb = enums(a), enums(b)
    for name in sorted(set(eb) - set(ea)):
        print(f"ENUM ADDED {name}: {sorted(eb[name].items(), key=lambda kv: kv[1])}")
    for name in sorted(set(ea) - set(eb)):
        print(f"ENUM REMOVED {name}")
    renumbered = 0
    for name in sorted(set(ea) & set(eb)):
        for member in sorted(set(eb[name]) - set(ea[name])):
            print(f"ENUM MEMBER ADDED {name}.{member} = {eb[name][member]}")
        for member in sorted(set(ea[name]) - set(eb[name])):
            print(f"ENUM MEMBER REMOVED {name}.{member} (was {ea[name][member]})")
        for member in sorted(set(ea[name]) & set(eb[name])):
            if ea[name][member] != eb[name][member]:
                renumbered += 1
                print(f"ENUM RENUMBERED {name}.{member}: {ea[name][member]} -> {eb[name][member]}")
    print(f"enums renumbered members: {renumbered}")

    def messages(doc):
        out = {}
        for m in doc.get("messages") or []:
            out[m.get("name")] = m
        return out

    ma, mb = messages(a), messages(b)
    for name in sorted(set(mb) - set(ma)):
        print(f"MESSAGE ADDED {name} id={mb[name].get('id')}")
    for name in sorted(set(ma) - set(mb)):
        print(f"MESSAGE REMOVED {name} id={ma[name].get('id')}")
    for name in sorted(set(ma) & set(mb)):
        if ma[name].get("id") != mb[name].get("id"):
            print(f"MESSAGE ID CHANGED {name}: {ma[name].get('id')} -> {mb[name].get('id')}")
        if field_sig(ma[name].get("fields")) != field_sig(mb[name].get("fields")):
            print(f"MESSAGE FIELDS CHANGED {name}: "
                  f"{field_sig(ma[name].get('fields'))} -> {field_sig(mb[name].get('fields'))}")

    def behaviours(doc):
        out = {}
        for bh in doc.get("behaviours") or []:
            out[bh.get("name")] = bh
        return out

    ba, bb = behaviours(a), behaviours(b)
    for name in sorted(set(bb) - set(ba)):
        print(f"BEHAVIOUR ADDED {name}")
    for name in sorted(set(ba) - set(bb)):
        print(f"BEHAVIOUR REMOVED {name}")
    changed = 0
    for name in sorted(set(ba) & set(bb)):
        fa = json.dumps(ba[name], sort_keys=True)
        fb = json.dumps(bb[name], sort_keys=True)
        if fa != fb:
            changed += 1
            print(f"BEHAVIOUR CHANGED {name}")
    print(f"behaviours changed (any field): {changed} of {len(set(ba) & set(bb))} common")

    for section in ("writers", "readers", "generated_writers"):
        sa, sb = a.get(section) or {}, b.get(section) or {}
        added = sorted(set(sb) - set(sa))
        removed = sorted(set(sa) - set(sb))
        if added or removed:
            print(f"{section}: +{len(added)} -{len(removed)}")
            for name in added[:40]:
                print(f"  {section} ADDED {name}")
            for name in removed[:40]:
                print(f"  {section} REMOVED {name}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
