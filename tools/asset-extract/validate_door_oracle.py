"""Compare extracted streamed LCZ leaf position curves against a private Unity Oracle trace.

Run with Python -I, passing the freshly extracted identities.json and door-animation-v1.json.
Uses Unity's recorded state time and transition weight: this does not validate our Animator
clock, interruption handling, collision transforms or runtime physics.
"""
from __future__ import annotations

import json
import math
import sys
from pathlib import Path


def value(keys: list[list[float]], time: float) -> float:
    keys = sorted(keys)
    key = keys[0]
    for candidate in keys:
        if candidate[0] > time:
            break
        key = candidate
    dt = time - key[0]
    return ((key[1] * dt + key[2]) * dt + key[3]) * dt + key[4]


def position(clip: dict, panel: str, normalized: float) -> list[float]:
    binding = next(b for b in clip["bindings"] if b["path"].endswith(panel) and b["attribute"] == 1)
    time = min(max(normalized, 0.0), 1.0) * clip["clip_duration"]
    return [value(axis, time) for axis in binding["curves"]]


def main() -> int:
    if len(sys.argv) != 3:
        raise SystemExit("usage: python -I validate_door_oracle.py identities.json door-animation-v1.json")
    identities = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8-sig"))
    trace = json.loads(Path(sys.argv[2]).read_text(encoding="utf-8-sig"))
    if trace["format"] != "sloracle-door-animation-v1":
        raise ValueError("unsupported Oracle trace")
    prefab = next(p for p in identities["prefabs"] if p.get("object") == "LCZ BreakableDoor")
    animation = next(b["door"]["animation"] for b in prefab["behaviours"] if b.get("door", {}).get("animation"))
    clips = animation["compiled_curves"]
    worst = 0.0
    count = 0
    for sample in trace["samples"]:
        phase = sample["phase"]
        if phase not in ("open", "close"):
            continue
        layer = sample["layers"][0]
        mode = "open" if phase == "open" else "close"
        for panel in ("Door_Left_Group", "Door_Right_Group"):
            if layer["transition"]:
                weight = 1.0 - layer["clips"][0]["weight"]
                target = position(clips[mode], panel, layer["next_normalized_time"])
                old_mode = "close" if mode == "open" else "open"
                old = position(clips[old_mode], panel, 1.0)
                expected = [old[i] * (1.0 - weight) + target[i] * weight for i in range(3)]
            else:
                expected = position(clips[mode], panel, layer["normalized_time"])
            observed = next(leaf for leaf in sample["leaves"] if leaf["path"].endswith(panel))["transform"]["local_position"]
            error = math.dist(expected, observed)
            worst = max(worst, error)
            count += 1
    if count == 0:
        raise ValueError("no opening or closing samples")
    print(f"samples={count} max_local_position_error_m={worst:.9f} (recorded Animator time and weight)")
    return 0 if worst < 0.0001 else 1


if __name__ == "__main__":
    raise SystemExit(main())
