"""Offline checks for the opt-in benchmark. These never launch a host."""

import runpy

import pytest

from tests import REPO_ROOT


bench = runpy.run_path(str(REPO_ROOT / "scripts/tests/benchmark-host.py"))
point = bench["Point"]
family = frozenset({(100, 1.0), (101, 2.0)})


def test_idle_cost_excludes_growth_and_uses_family_cpu():
    samples = [
        point(0, frozenset({(100, 1.0)}), 3000, 0),
        point(1, family, 900, 1.0),
        point(2, family, 700, 1.125),
        point(3, family, 800, 1.25),
    ]
    result = bench["memory_stats"](samples, 1, {101})
    assert result == {"idle_cpu_pct_one_core": 12.5, "idle_seconds": 2.0,
                      "peak_rss_bytes": 3000, "settled_rss_bytes": 800,
                      "samples": 4, "process_count": 2}
    with pytest.raises(AssertionError, match="worker left"):
        bench["memory_stats"](samples, 1, {999})
    samples[-1] = point(3, frozenset({(100, 1.0), (101, 3.0)}), 800, 1.25)
    with pytest.raises(AssertionError, match="family changed"):
        bench["memory_stats"](samples, 1, {101})


def test_summary_keeps_phases_separate_and_reports_nearest_rank():
    rows = [{"cold": {"ms": i}, "warm": {"ms": 3}} for i in range(20, 0, -1)]
    result = bench["summarize"](rows)
    assert result["cold"]["ms"] == {"min": 1, "median": 10.5, "p95": 19, "max": 20}
    assert result["warm"]["ms"]["median"] == 3
