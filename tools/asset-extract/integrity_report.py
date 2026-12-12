"""Audit extracted room identity joins and collider ownership without modifying the data."""

import argparse
import json
import math
from collections import Counter, defaultdict
from pathlib import Path


def finite_vector(value, length):
    return isinstance(value, list) and len(value) == length and all(
        isinstance(component, (float, int)) and math.isfinite(component) for component in value
    )


def audit(mapgen, identities, colliders):
    counts = Counter(dict.fromkeys((
        "resolved", "missing", "ambiguous", "duplicate_identity_keys", "duplicate_paths",
        "ambiguous_collider_owners", "resolved_collider_sources", "wrong_nearest_collider_owner",
        "unmapped_collider_owners", "unmapped_collider_sources", "invalid_transforms",
    ), 0))
    findings = defaultdict(list)
    by_source = defaultdict(list)
    by_path = defaultdict(list)

    def report(kind, **context):
        counts[kind] += 1
        findings[kind].append(context)

    for template in identities["nested"]:
        if source := template.get("source_key"):
            by_source[source].append(template)
        by_path[template["root"], template["path"]].append(template)
    for source, entries in sorted(by_source.items()):
        if len(entries) > 1:
            report("duplicate_identity_keys", source=source, count=len(entries))

    for room_key, room in sorted(mapgen["rooms"].items()):
        path_counts = Counter(entry["path"] for entry in room["identities"])
        entries_by_path = defaultdict(list)
        for entry in room["identities"]:
            entries_by_path[entry["path"]].append(entry)
        for path, count in sorted(path_counts.items()):
            if count > 1:
                report("duplicate_paths", room=room_key, path=path, count=count)

        for entry in room["identities"]:
            path = entry["path"]
            source = entry.get("source_key")
            matches = by_source.get(source, [])
            scope = {"room": room_key, "path": path, "source": source}
            if not matches and path_counts[path] == 1:
                matches = by_path.get((room["prefab"], path), [])
            if len(matches) == 1 and (matches[0]["root"], matches[0]["path"]) == (room["prefab"], path):
                counts["resolved"] += 1
            elif matches or path_counts[path] > 1:
                report("ambiguous", **scope)
            else:
                report("missing", **scope)
            if (not finite_vector(entry.get("local_position"), 3)
                    or not finite_vector(entry.get("local_rotation"), 4)
                    or not finite_vector(entry.get("local_scale"), 3)):
                report("invalid_transforms", **scope)

        for collider in colliders["prefabs"].get(f"room:{room_key}", []):
            scope = {"room": room_key, "path": collider["path"]}
            if not finite_vector(collider["matrix"], 12):
                report("invalid_transforms", **scope)
            if owner := collider.get("identity"):
                if path_counts[owner] > 1:
                    report("ambiguous_collider_owners", owner=owner, **scope)
                elif not path_counts[owner]:
                    report("unmapped_collider_owners", owner=owner, **scope)
                if source := collider.get("identity_source"):
                    entries = entries_by_path[owner]
                    exact = [entry for entry in entries if entry.get("source_key") == source]
                    if len(exact) != 1:
                        report("unmapped_collider_sources", owner=owner, source=source, **scope)
                        continue
                    counts["resolved_collider_sources"] += 1
                    if (len(entries) > 1 and finite_vector(collider["matrix"], 12)
                            and all(finite_vector(entry.get("local_position"), 3) for entry in entries)):
                        point = [collider["matrix"][i] for i in (3, 7, 11)]
                        nearest = min(entries, key=lambda entry: math.dist(point, entry["local_position"]))
                        if nearest is not exact[0]:
                            report("wrong_nearest_collider_owner", owner=owner, source=source,
                                   nearest=nearest.get("source_key"), **scope)

    return {"counts": dict(counts), "findings": dict(findings)}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("world", type=Path, help="directory containing the local JSON extracts")
    args = parser.parse_args()
    report = audit(*(json.loads((args.world / name).read_bytes()) for name in (
        "mapgen.json", "identities.json", "colliders.json",
    )))
    print(json.dumps(report, indent=2, ensure_ascii=True))


if __name__ == "__main__":
    main()
