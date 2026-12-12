#!/usr/bin/env python3
"""Compare two SCPSL_Data/Managed directories (e.g. 14.2.9 vs 15.0).

Usage: python3 -I dll_inventory.py <managed-a> <managed-b> [labels...]
Prints added/removed/changed DLLs with sizes and SHA-256 prefixes.
Outputs are reports only; never commit DLLs or extracts derived from them.
"""
import hashlib
import pathlib
import sys


def inventory(managed: pathlib.Path):
    out = {}
    for p in sorted(managed.glob("*.dll")):
        data = p.read_bytes()
        out[p.name] = (len(data), hashlib.sha256(data).hexdigest()[:12])
    return out


def main():
    if len(sys.argv) < 3:
        print(__doc__)
        return 2
    a_dir, b_dir = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
    a_label = sys.argv[3] if len(sys.argv) > 3 else a_dir.name
    b_label = sys.argv[4] if len(sys.argv) > 4 else b_dir.name
    a, b = inventory(a_dir), inventory(b_dir)
    print(f"# DLL inventory: {a_label} vs {b_label}")
    print(f"counts: {a_label}={len(a)} {b_label}={len(b)}")
    for name in sorted(set(b) - set(a)):
        print(f"ADDED    {name} size={b[name][0]} sha={b[name][1]}")
    for name in sorted(set(a) - set(b)):
        print(f"REMOVED  {name} size={a[name][0]} sha={a[name][1]}")
    for name in sorted(set(a) & set(b)):
        if a[name] != b[name]:
            print(f"CHANGED  {name} size {a[name][0]} -> {b[name][0]} sha {a[name][1]} -> {b[name][1]}")
    print("unchanged:", sum(1 for n in set(a) & set(b) if a[n] == b[n]))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
