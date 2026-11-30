"""Root conftest — path setup, markers, and universal fixtures."""

import sys
from pathlib import Path

import pytest

# This file is a standalone script that needs a live controller and a built
# ozma-agent binary; its ``test_*`` helpers take arguments rather than pytest
# fixtures, so they must not be collected as tests.
collect_ignore = ["test_e2e_rust_agent.py"]

# Fix imports: add all source directories to sys.path so that
# `from agent_engine import AgentEngine` works from any CWD.
_ROOT = Path(__file__).resolve().parent.parent
for _subdir in ("controller", "softnode", "node", "agent", "ozmalib/py"):
    _p = str(_ROOT / _subdir)
    if _p not in sys.path:
        sys.path.insert(0, _p)


def pytest_configure(config):
    config.addinivalue_line("markers", "unit: fast unit test, no external deps")
    config.addinivalue_line("markers", "e2e: end-to-end, requires infrastructure")
    config.addinivalue_line("markers", "security: security/compliance test")
    config.addinivalue_line("markers", "hardware: requires physical hardware (HDMI capture card, etc.)")
    config.addinivalue_line("markers", "slow: takes >5 seconds")


requires_hardware = pytest.mark.hardware


@pytest.fixture
def data_dir():
    """Path to the test data directory."""
    return Path(__file__).parent / "data"
