"""Run with python -I tools/asset-extract/test_integrity_report.py."""

import runpy
import unittest
from pathlib import Path

audit = runpy.run_path(str(Path(__file__).with_name("integrity_report.py")))["audit"]


class IntegrityTest(unittest.TestCase):
    def test_same_path_uses_identity_even_when_the_other_sibling_is_nearer(self):
        room, path = "example", "Room/Repeated"
        def entry(source, x):
            return {"path": path, "source_key": source, "local_position": [x, 0, 0],
                    "local_rotation": [0, 0, 0, 1], "local_scale": [1, 1, 1]}

        entries = [entry("file:1", 0), entry("file:2", 10)]
        identity = {"nested": [{"root": "Room", **item} for item in entries]}
        mapgen = {"rooms": {room: {"prefab": "Room", "identities": entries}}}
        collider = {"prefabs": {f"room:{room}": [
            {"path": path + "/mesh", "identity": path, "identity_source": "file:2",
             "matrix": [1, 0, 0, 1, 0, 1, 0, 0, 0, 0, 1, 0]},
        ]}}
        report = audit(mapgen, identity, collider)
        self.assertEqual(report["counts"]["resolved"], 2)
        self.assertEqual(report["counts"]["resolved_collider_sources"], 1)
        self.assertEqual(report["counts"]["wrong_nearest_collider_owner"], 1)
        self.assertEqual(report["findings"]["wrong_nearest_collider_owner"][0]["source"], "file:2")


if __name__ == "__main__":
    unittest.main()
