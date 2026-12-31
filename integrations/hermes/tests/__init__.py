"""Tests for the Letopis Hermes plugin. Hermes itself is not installed here, so a minimal
stub of its `agent` package (tests/stub) stands in for it."""

import os
import sys

_STUB = os.path.join(os.path.dirname(os.path.abspath(__file__)), "stub")
if _STUB not in sys.path:
    sys.path.insert(0, _STUB)
