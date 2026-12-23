"""Checkout paths shared by the Python integration suites."""

from pathlib import Path

TEST_ROOT = Path(__file__).resolve().parent
WORKER_ROOT = TEST_ROOT.parent
REPO_ROOT = WORKER_ROOT.parent
