"""The plugin manifest names a kind Hermes accepts for a memory provider."""

import os
import re
import unittest

MANIFEST = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "letopis", "plugin.yaml")


class ManifestTests(unittest.TestCase):
    def test_kind_is_exclusive(self):
        with open(MANIFEST) as f:
            match = re.search(r"^kind:\s*(\S+)\s*$", f.read(), re.MULTILINE)
        self.assertIsNotNone(match, "plugin.yaml has no kind")
        self.assertEqual(match.group(1), "exclusive")


if __name__ == "__main__":
    unittest.main()
