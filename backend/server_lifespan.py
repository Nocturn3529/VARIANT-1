"""Lifespan start/stop workers for the composition root.

Bodies live here. They receive the process ``AppHost`` and read its lowercase
service fields directly.
"""

from __future__ import annotations

import asyncio
import logging
from typing import Any


def _router(h: Any):
    return getattr(h, "router", None)


def _hub(h: Any):
    return getattr(h, "hub", None)


def _record_worker_failure(
    h: Any,
    name: str,
    exc: BaseException | str,
    *,
    degrade: bool,
) -> None:
    message = str(exc or "worker exited unexpectedly")
    failures = list(getattr(h, "startup_failures", None) or [])
    failures.append({"worker": str(name), "error": message})
    h.startup_failures = failures[-20:]
    if degrade:
        h.startup_ready = False
        h.startup_error = f"{name}: {message}"
    print(f"[variant1-backend] worker {name} failed: {message}", flush=True)


def _supervise_task(
    h: Any,
    awaitable: Any,
    *,
    name: str,
    long_lived: bool,
    degrade: bool,
) -> asyncio.Task:
    task = asyncio.create_task(awaitable, name=name)

    def _completed(done: asyncio.Task) -> None:
        if done.cancelled():
            return
        try:
            exc = done.exception()
        except asyncio.CancelledError:
            return
        if exc is not None:
            _record_worker_failure(h, name, exc, degrade=degrade)
        elif long_lived:
            _record_worker_failure(
                h, name, "worker exited unexpectedly", degrade=degrade
            )

    task.add_done_callback(_completed)
    return task


async def start_critical_services(h: Any) -> None:
    """Initialize durable identity/runtime state required before readiness."""
    runtime = h.require_runtime()
    children = getattr(getattr(runtime, "catalog", None), "children", None)
    hub = _hub(h)
    if children is not None and hub is not None:
        children.bind_change_publisher(
            hub.broadcast, loop=asyncio.get_running_loop()
        )
    runtime.lifecycle.dev_reset_on_launch()
    summary = await runtime.session_runtimes.startup_reconcile(
        runtime.sessions
    )
    print(
        f"[session] session runtimes ready chats={summary['chats']} "
        f"tickets_requeued={summary['tickets_requeued']} "
        f"tickets_completed={summary['tickets_completed']} "
        f"deletions_deferred={summary.get('deletions_deferred', 0)}",
        flush=True,
    )
    if children is not None:
        await children.reconcile_runtime_sagas()
    await runtime.work.start()


async def start_optional_services(h: Any) -> None:
    """Warm optional engines, sidecars, and event workers."""
    runtime = h.require_runtime()
    router = _router(h)
    hub = _hub(h)
    async def optional(name, start):
        try:
            await start()
            return True
        except Exception as exc:
            _record_worker_failure(h, name, exc, degrade=False)
            return False

    async def broadcast_status():
        if hub is not None:
            await hub.broadcast(h.engine_status_message())

    try:
        extension_runtime = getattr(runtime, "extensions", None)
        if extension_runtime is not None:
            state = await extension_runtime.start()
            print(
                f"[variant1-backend] extension runtime v2 ready "
                f"(packages={len(state.get('installed') or ())}, "
                f"mcp={len(state.get('mcp') or ())})",
                flush=True,
            )
    except Exception as e:
        _record_worker_failure(h, "extensions", e, degrade=False)
    try:
        from model_runtime.external_runtime import ExternalOpenAIRuntime

        if (router is not None and router.wants_local_engine()
                and not isinstance(getattr(router, "engine", None), ExternalOpenAIRuntime)):
            await runtime.models.reconcile_local_engine()
            print("[variant1-backend] local engine ready", flush=True)
    except Exception as exc:
        _record_worker_failure(h, "local-engine", exc, degrade=False)
    await optional("engine-status", broadcast_status)

    retry = []
    for name in ("peers", "goals"):
        service = getattr(runtime, name, None)
        if service is not None and not await optional(name, service.start):
            retry.append((name, service.start))

    try:
        loop0 = asyncio.get_event_loop()
        hardware = await loop0.run_in_executor(None, runtime.lifecycle.detect_hardware)
        h.hardware = hardware
        print(
            f"[variant1-backend] hardware: tier {hardware['tier']} "
            f"(gpu={hardware.get('gpu')}, vram={hardware.get('vram_mb')}MiB, "
            f"ram={hardware.get('ram_mb')}MiB)",
            flush=True,
        )
    except Exception as e:
        _record_worker_failure(h, "hardware", e, degrade=False)
    await optional("engine-status", broadcast_status)

    try:
        recipes = getattr(h, "runtime_recipes", None)
        autostart = next(
            (row for row in (recipes.recipes if recipes is not None else []) if row.get("autostart")),
            None,
        )
        if recipes is not None and autostart is not None:
            recipes.launch_on_startup(str(autostart["id"]))
            print(f"[variant1-backend] inference recipe autostart queued: {autostart['name']}", flush=True)
    except Exception as e:
        _record_worker_failure(h, "recipe-autostart", e, degrade=False)

    await optional("orphan-recovery", runtime.lifecycle.check_orphaned_task)
    try:
        ws = getattr(h, "tools_cfg", None)
        mgr = getattr(h, "searxng", None)
        if mgr is not None and ws is not None:
            cfg = ws.web_search if hasattr(ws, "web_search") else {}
            from web_search.providers import provider_name
            from web_search.selection import may_start
            provider = provider_name(cfg or {})
            searx = (cfg or {}).get("searxng") if isinstance((cfg or {}).get("searxng"), dict) else {}
            mgr.configure(searx)
            if provider == "searxng" and may_start(cfg, mgr.base_url):
                await mgr.ensure_started_if_autostart()
                print(
                    f"[variant1-backend] searxng "
                    f"{'ready' if mgr.ready else 'cold'} "
                    f"at {mgr.base_url} "
                    f"(autostart={mgr.autostart}, docker={mgr.docker_available()})",
                    flush=True,
                )
    except Exception as e:
        _record_worker_failure(h, "searxng", e, degrade=False)
    bg = getattr(h, "background_tasks", None)
    if bg is not None:
        kernel_runtime = runtime.kernel
        async def _kernel_reaper_loop():
            while True:
                await asyncio.sleep(30.0)
                await kernel_runtime.reap_idle()

        bg.spawn(
            _kernel_reaper_loop(),
            name="kernel-reaper",
            reporter=lambda name, exc: _record_worker_failure(
                h, name, exc, degrade=True
            ),
        )

    for name, start in retry:
        await optional(name, start)


async def start_workers(h: Any) -> list:
    """Complete critical initialization, then launch supervised workers."""
    lifecycle = h.require_runtime().lifecycle
    h.startup_ready = False
    h.startup_error = ""
    h.startup_failures = []
    try:
        await lifecycle.start_critical_services()
        tasks = [
            _supervise_task(
                h, observe_event_loop(h), name="event-loop-timing",
                long_lived=True, degrade=False,
            ),
            _supervise_task(
                h,
                lifecycle.start_optional_services(),
                name="optional-service-startup",
                long_lived=False,
                degrade=False,
            ),
            _supervise_task(
                h,
                lifecycle.automation_loop(),
                name="automation-loop",
                long_lived=True,
                degrade=True,
            ),
        ]
        gateway = getattr(h, "gateway", None)
        if gateway is not None and hasattr(gateway, "start"):
            tasks.append(_supervise_task(
                h,
                gateway.start(),
                name="messaging-gateway-start",
                long_lived=False,
                degrade=False,
            ))
        h.startup_ready = True
        return tasks
    except Exception as exc:
        h.startup_ready = False
        h.startup_error = str(exc)
        _record_worker_failure(h, "critical-startup", exc, degrade=True)
        raise


async def observe_event_loop(h: Any) -> None:
    """Constant-space timing evidence; this never changes watchdog decisions."""
    loop = asyncio.get_running_loop()
    h.event_loop_timing = {}
    last_warning = float('-inf')
    while True:
        scheduled = loop.time() + 1.0
        await asyncio.sleep(1.0)
        observed = loop.time()
        lag = round(max(0.0, observed - scheduled) * 1000, 1)
        previous = h.event_loop_timing
        h.event_loop_timing = {'samples': previous.get('samples', 0) + 1,
            'last_lag_ms': lag, 'max_lag_ms': max(previous.get('max_lag_ms', 0), lag)}
        if lag >= 250 and observed - last_warning >= 30:
            logging.getLogger(__name__).warning('health:event_loop_lag lag_ms=%s', lag)
            last_warning = observed


async def shutdown(h: Any) -> dict:
    """Continue independent teardown and return identified cleanup failures."""
    import logging
    h.startup_ready = False
    runtime = h.require_runtime()
    failures = []

    async def close(name, operation, *, sync=False):
        try:
            result = await asyncio.to_thread(operation) if sync else await operation()
            if isinstance(result, dict) and result.get("ok") is False:
                raise RuntimeError(str(result.get("failures") or result))
            return True
        except Exception as exc:
            failure = {"service": name, "error_type": type(exc).__name__, "error": str(exc)}
            failures.append(failure)
            logging.getLogger(__name__).exception("shutdown failed for %s", name)
            return False

    peer_publication = getattr(h, "peer_bridge_publication", None)
    goals = getattr(runtime, "goals", None)
    if goals is not None and callable(getattr(goals, "shutdown", None)):
        await close("goals", goals.shutdown)
    if peer_publication is not None:
        await close("peer_bridge_ingress", peer_publication.close, sync=True)
    gateway = getattr(h, "gateway", None)
    if gateway is not None:
        if callable(getattr(gateway, "close_ingress", None)):
            await close("messaging.ingress", gateway.close_ingress)
            await close("messaging.drain", gateway.drain)
        else:
            await close("messaging", gateway.stop)
    grok_peers = getattr(h, "grok_peer_integration", None)
    if grok_peers is not None and callable(getattr(grok_peers, "shutdown", None)):
        await close("grok_peer_integration", grok_peers.shutdown)
    for name in ("peers", "work", "extensions", "browser"):
        service = getattr(runtime, name, None)
        if service is not None:
            await close(name, service.shutdown)
    desktop = getattr(runtime, "desktop", None)
    if desktop is not None and await close("desktop", desktop.close, sync=True):
        from desktop_fabric import uninstall_desktop_fabric
        await close("desktop.uninstall", lambda: uninstall_desktop_fabric(h, desktop), sync=True)
    for name in ("coding", "execution"):
        service = getattr(runtime, name, None)
        if service is not None:
            await close(name, service.shutdown, sync=True)
    sessions, kernel = runtime.session_runtimes, runtime.kernel
    if getattr(kernel, "registry", None) is sessions:
        await close("session_runtimes", lambda: sessions.shutdown(defer_to_kernel_manager=kernel))
    else:
        await close("session_runtimes", sessions.shutdown)
    await close("kernel", kernel.shutdown)
    for name in ("local_models", "inference_benchmarks", "runtime_recipes", "runtime_installer"):
        service = getattr(h, name, None)
        if service is not None and hasattr(service, "shutdown"):
            await close(name, service.shutdown)
    background = getattr(h, "background_tasks", None)
    if background is not None:
        await close("background_tasks", background.cancel_all)
    mcp = getattr(h, "mcp", None)
    if mcp is not None:
        await close("mcp", mcp.disconnect_all)
    voice = getattr(h, "voice", None)
    if voice is not None:
        await close("voice", voice.stop)
    search = getattr(h, "searxng", None)
    if search is not None:
        await close("searxng", lambda: search.stop(force=False))
    router = _router(h)
    if router is not None:
        await close("models", router.stop)
    h.shutdown_result = {"ok": not failures, "failures": failures}
    return h.shutdown_result
