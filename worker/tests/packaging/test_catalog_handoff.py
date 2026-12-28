"""Keep the install rehearsal's synthetic catalog approval narrow."""

import pytest

from tests.packaging import test_release_handoff as handoff


def test_unchanged_catalog_needs_no_approval(monkeypatch):
    monkeypatch.setattr(handoff, "catalog", lambda ws: {"rebase_required": False})
    assert handoff.review_focus_catalog(None, "chat", {}) is None


@pytest.mark.parametrize("change", [
    "other-release", "reverse", "other-reason", "other-revision", "mutation",
    "active-slot", "running-kernel", "selected-category",
])
def test_handoff_refuses_unreviewed_changes_before_control(monkeypatch, change):
    prior, target = handoff.FOCUS_CATALOGS
    before = {
        "source": "native", "exists": True, "catalog_release_id": prior,
        "current_catalog_release_id": prior, "mount_revision": 0, "mutation_enabled": False,
        "selected_category_id": None, "active_slots": [], "rebase_required": False,
    }
    if change == "other-release":
        target = "astb.catalog.000000000000000000000000.v0"
    hint = {
        "reason": "stale_catalog_release", "expected_release_id": prior,
        "target_release_id": target, "expected_mount_revision": 0,
        "requires_idle": True, "requires_kernel_restart": True,
    }
    state = dict(before, rebase_required=True, current_catalog_release_id=target, rebase_hint=hint)
    if change == "other-reason":
        hint["reason"] = "stale_mutation_overlay"
    elif change == "other-revision":
        hint["expected_mount_revision"] = 1
    elif change == "mutation":
        before["mutation_enabled"] = True
    elif change == "active-slot":
        before["active_slots"] = ["slot"]
    elif change == "selected-category":
        before["selected_category_id"] = "custom"

    monkeypatch.setattr(handoff, "catalog", lambda ws: state)
    monkeypatch.setattr(handoff, "inventory", lambda ws: [{}] if change == "running-kernel" else [])
    monkeypatch.setattr(handoff, "control", lambda *a, **kw: pytest.fail("unexpected approval"))
    with pytest.raises(AssertionError, match="unexpected catalog transition"):
        handoff.review_focus_catalog(None, "chat", before, returning=change == "reverse")
