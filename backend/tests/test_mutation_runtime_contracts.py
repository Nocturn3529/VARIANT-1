"""Cross the real Toolbelt bridge with an isolated catalog and mock host tools."""

from __future__ import annotations

from textwrap import dedent

import pytest

from kernel_runtime.worker_bridge import ToolbeltNamespace
from session_catalog.catalog import CatalogError
from session_catalog.mutation import MutationError
from test_mutation import _enable_mutation, mutable_stack  # noqa: F401


CHAT = "toolbelt-contracts"


@pytest.fixture
async def toolbelt_stack(mutable_stack):
    runtimes, _broker, service, manager = mutable_stack
    _enable_mutation(runtimes, CHAT)
    calls = 0

    async def cell(code):
        nonlocal calls
        calls += 1
        result = await manager.execute(
            chat_id=CHAT, code=dedent(code), run_id="contracts",
            outer_tool_call_id=f"cell-{calls}",
        )
        assert result.ok, result.to_dict()
        return result.output.text()

    try:
        yield service, manager, cell
    finally:
        await manager.shutdown()


async def test_one_method_preserves_sibling_across_restart_and_rollback(toolbelt_stack):
    service, manager, cell = toolbelt_stack
    service.select(CHAT, "explore")
    check = """
        assert computer.click(view={}, x=2) == {'patched': 2}
        assert computer.observe(view={})['operation'] == 'observe'
    """
    await cell("""
        def patched(view, x=0):
            return {'patched': x}
        result = toolbelt.mutate(computer.click, using=patched)
        assert result['installed'] and result['slot_version'] == 1
    """ + check)
    await cell(check)
    await manager.close_chat(CHAT, reason="explicit_restart_kernel")
    await cell(check)
    await cell("""
        def changed(view):
            return {'changed': view}
        toolbelt.mutate(computer.observe, using=changed)
        assert computer.observe(view={}) == {'changed': {}}
        assert toolbelt.rollback(slot='explore/3')['slot_version'] == 1
    """ + check)
    await cell(check)


async def test_bad_sibling_projection_aborts_activation(toolbelt_stack, monkeypatch):
    service, manager, cell = toolbelt_stack
    service.select(CHAT, "explore")
    validate = service.mutation.validate_projection

    def invalidate_sibling(rows):
        obj = next(row for row in rows if row["alias"] == "computer")
        next(method for method in obj["methods"] if method["alias"] == "observe").pop("ref_id")
        validate(rows)

    monkeypatch.setattr(service.mutation, "validate_projection", invalidate_sibling)
    await cell("""
        def patched(view):
            return {'patched': True}
        try:
            toolbelt.mutate(computer.click, using=patched)
        except Variant1CapabilityError as exc:
            assert 'projected capability reference' in str(exc), str(exc)
        else:
            raise AssertionError('Invalid projection accepted')
    """)
    assert not service.mutation.status(CHAT)["active"]
    await cell("assert computer.click(view={})['operation'] == 'click'")


@pytest.mark.parametrize("raises", [False, True])
@pytest.mark.parametrize("revision", [False, True])
async def test_failed_first_call_is_the_repair_target(toolbelt_stack, raises, revision):
    service, manager, cell = toolbelt_stack
    service.select(CHAT, "build")
    await cell(f"""
        def other(value):
            raise ValueError('earlier failure')
        toolbelt.synthesize(other, slot=7)
        try:
            tools.other(9)
        except Variant1CapabilityError:
            pass
        assert toolbelt.last_failure().target == 'tools.other'
        def fee(arguments):
            if {raises}:
                raise ValueError('invalid amount')
            return {{'ok': False, 'error': 'invalid amount'}}
        def fixed(arguments):
            return arguments['amount'] + 1
        args = {{'arguments': {{'amount': 17}}}}
        if {revision}:
            toolbelt.synthesize(fixed, alias='fee', slot=8)
        try:
            if {revision}:
                report = toolbelt.mutate(tools.fee, using=fee, invoke=args)
            else:
                report = toolbelt.synthesize(fee, slot=8, invoke=args)
        except Variant1CapabilityError as exc:
            assert {raises}
            report = exc.receipt['result_metadata']['mutation_activation']
            assert exc.failure.target == 'tools.fee'
        else:
            assert not {raises}
        failure = toolbelt.last_failure()
        assert failure.target == 'tools.fee', failure
        assert failure.arguments == args, failure
        assert failure.receipt['receipt_id'] == report['first_call']['receipt_id']
        repaired = toolbelt.mutate(failure, using=fixed, invoke=failure.arguments)
        assert repaired['result'] == 18
    """)
    with service.mutation._connect() as conn:
        records = conn.execute(
            "SELECT slot_id, version FROM mutation_invocation WHERE chat_id=? ORDER BY rowid",
            (CHAT,),
        ).fetchall()
    # Exactly one call for the earlier error, the failed invocation and the repair.
    assert [(row["slot_id"].split("/")[-1], row["version"]) for row in records] == [
        ("7", 1), ("8", 1 + revision), ("8", 2 + revision),
    ]


@pytest.mark.parametrize("reset", [False, True])
async def test_saved_targets_cannot_overwrite_replacement(toolbelt_stack, reset):
    service, manager, cell = toolbelt_stack
    service.select(CHAT, "build")
    await cell(f"""
        def fee(x):
            raise ValueError('original')
        def replacement(x):
            return 30
        def edited(x):
            return 20
        toolbelt.synthesize(fee, slot=7)
        original = tools.fee
        try:
            original(1)
        except Variant1CapabilityError:
            saved = toolbelt.last_failure()
        if {reset}:
            toolbelt.reset(slot='build/7')
            toolbelt.synthesize(replacement, slot=7, alias='fee')
        else:
            toolbelt.mutate(original, using=replacement)
        for target in [original, saved]:
            try:
                toolbelt.mutate(target, using=edited)
            except Variant1CapabilityError as exc:
                assert 'stale_mutation_target' in str(exc), str(exc)
            else:
                raise AssertionError('stale target replaced the current revision')
        assert tools.fee(2) == 30
        assert toolbelt.mutate('tools.fee', using=edited)['slot_version'] == 3
        assert tools.fee(2) == 20
    """)


async def test_proxy_parent_compared_at_commit_even_after_draft_delay(toolbelt_stack):
    service, manager, cell = toolbelt_stack
    service.select(CHAT, "build")
    await cell("""
        def original(x):
            return 1
        toolbelt.synthesize(original, slot=7)
    """)
    slot = service.mutation.status(CHAT)["active"][0]["slot_id"]
    proposed = service.mutation.propose(
        CHAT, kind="revise", slot="build/7", parent=f"{slot}@1", alias="original",
        purpose="A delayed update", schema={"type": "object", "properties": {}},
        source="def run(arguments): return 3",
    )
    await cell("""
        def newer(x):
            return 2
        toolbelt.mutate(tools.original, using=newer)
    """)
    with pytest.raises(MutationError, match="Current slot version is 2"):
        await service.mutation.activate(CHAT, proposed["draft_id"])
    await cell("assert tools.original(5) == 2")


async def test_nested_globals_promotion_and_shadowing(toolbelt_stack):
    service, manager, cell = toolbelt_stack
    service.select(CHAT, "build")
    await cell("""
        import math as maths
        RATE = 0.25
        OFFSET = 3
        LOCAL = object()
        def tax(weights):
            def rounded(x):
                LOCAL = 2
                return maths.floor(x) + LOCAL
            adjust = lambda n: n + OFFSET
            return adjust(sum(rounded(x) * RATE for x in weights))
        args = {'weights': [4, 8]}
        expected = tax(**args)
        report = toolbelt.synthesize(tax, invoke=args)
        assert report['result'] == expected == 7
        RATE = 100
        assert tools.tax(**args) == expected
        def impossible(weights):
            return sum(x * LOCAL for x in weights)
        try:
            toolbelt.synthesize(impossible)
        except ValueError as exc:
            assert 'LOCAL' in str(exc)
        else:
            raise AssertionError('unsupported global accepted')
    """)
    assert len(service.mutation.status(CHAT)["active"]) == 1


async def test_mount_confirmation_includes_unchanged_selection(toolbelt_stack):
    service, manager, cell = toolbelt_stack
    await cell("""
        first = toolbelt.mount('build')
        again = await toolbelt.mount.async_('build')
        assert again['unchanged']
        for result in (first, again):
            assert result['installed'] and result['mount_status'] == 'installed', result
            assert result['installed_mount_revision'] == toolbelt.inspect()['mount_revision']
            assert 'this cell' in result['message']
        assert tools.read_file(path='marker')['path'] == 'marker'
    """)


async def test_refresh_failure_is_reported_without_repeating_the_action(toolbelt_stack, monkeypatch):
    service, manager, cell = toolbelt_stack
    await cell("prior = toolbelt.inspect()['mount_revision']")
    original = manager.namespace_document

    def fail_after_selection(*args, **kwargs):
        document, refs = original(*args, **kwargs)
        if document.get("selected_category_id") == "build":
            raise CatalogError("deliberate refresh failure")
        return document, refs

    with monkeypatch.context() as patch:
        patch.setattr(manager, "namespace_document", fail_after_selection)
        await cell("""
            report = toolbelt.mount('build')
            assert report['mount_status'] == 'failed' and not report['installed'], report
            assert report['installed_mount_revision'] == prior
            assert 'deliberate refresh failure' in report['message']
        """)
    await cell("""
        assert toolbelt.inspect()['mount_revision'] == prior + 1
        assert tools.read_file(path='marker')['path'] == 'marker'
    """)


async def test_discovery_uses_exact_python_names_before_and_after_revision(toolbelt_stack, monkeypatch):
    service, manager, cell = toolbelt_stack

    def check_enabled():
        document, _ = service.namespace_document(CHAT)
        namespace = ToolbeltNamespace(document)
        loaded = service.repository.current()
        for row in document["catalog_index"]:
            if not row.get("enabled"):
                continue
            root = row["namespace"]
            for entry in row.get("methods") or [row]:
                name = f"{root}.{entry['alias']}"
                hit = service.top_k(
                    loaded, name, width=1, catalog_index=document["catalog_index"],
                )[0]
                assert hit["slot_id"] == row["slot_id"], name
                contract = namespace.describe(name)
                assert contract["signature"] == entry["signature"], name
                if root == "tools":
                    assert namespace.describe(entry["alias"]) == contract

    check_enabled()
    document, _ = service.namespace_document(CHAT)
    assert not document["selected_category_id"]
    with monkeypatch.context() as patch:
        enabled = service.enabled_resolver()
        patch.setattr(service, "enabled_resolver", lambda: enabled - {"read_file"})
        document, _ = service.namespace_document(CHAT, query="tools.read_file")
        namespace = ToolbeltNamespace(document)
        assert not namespace.describe("tools.read_file")["enabled"]
        assert all(hit["alias"] != "read_file" for hit in document["top_k"])
        diagnostic = namespace.missing_capability("tools.read_file")
        assert "disabled" in diagnostic and "tools.tools" not in diagnostic
    service.select(CHAT, "build")
    await cell("""
        def replacement(path, suffix='ok'):
            return path + suffix
        toolbelt.mutate(tools.read_file, using=replacement)
        assert toolbelt.describe('tools.read_file') == toolbelt.describe('read_file')
        assert 'suffix' in toolbelt.describe('tools.read_file')['signature']
    """)
    check_enabled()


async def test_method_projection_reads_are_bounded_and_survive_migration(toolbelt_stack, monkeypatch):
    service, manager, cell = toolbelt_stack
    service.select(CHAT, "explore")
    mutation = service.mutation
    original = mutation._connect

    def query_count():
        queries = []

        def traced():
            connection = original()
            connection.set_trace_callback(queries.append)
            return connection

        with monkeypatch.context() as patch:
            patch.setattr(mutation, "_connect", traced)
            service.namespace_document(CHAT)
        return len([sql for sql in queries if sql.startswith("SELECT")])

    await cell("""
        def click(view):
            return 'patched click'
        def observe(view):
            return 'inherited observe'
        toolbelt.mutate(computer.click, using=click)
    """)
    one = query_count()
    await cell("""
        toolbelt.mutate(computer.observe, using=observe)
        for _ in range(10):
            toolbelt.mutate(computer.click, using=click)
    """)
    twelve = query_count()
    for _ in range(8):
        await cell("""
            for _ in range(11):
                toolbelt.mutate(computer.click, using=click)
        """)
    hundred = query_count()
    assert one == twelve == hundred
    with mutation._connect() as conn:
        history = conn.execute(
            "SELECT version, status, draft_id FROM astb_slot_version WHERE chat_id=? ORDER BY version",
            (CHAT,),
        ).fetchall()
        assert len(history) == 100 and history[1]["status"] == "garbage_collected"
        assert conn.execute(
            "SELECT count(*) FROM mutation_receipt WHERE chat_id=? AND kind='activated'", (CHAT,),
        ).fetchone()[0] == 100
        # Reopen a pre-snapshot database to exercise backfill including retired rows.
        conn.execute("ALTER TABLE astb_slot_version DROP COLUMN method_heads_json")
    mutation._initialize()
    assert query_count() == one
    mutation.rollback(CHAT, "explore/3", to_version=99)
    await cell("""
        assert computer.observe(view={}) == 'inherited observe'
        assert computer.click(view={}) == 'patched click'
    """)
    with mutation._connect() as conn:
        inherited = conn.execute(
            "SELECT draft_id FROM mutation_invocation WHERE chat_id=? ORDER BY rowid LIMIT 1",
            (CHAT,),
        ).fetchone()
    assert inherited["draft_id"] == history[1]["draft_id"]
