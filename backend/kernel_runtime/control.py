"""One host-control implementation shared by mounted kernel APIs and UI."""

from __future__ import annotations

from typing import Any



def manager(host: Any) -> Any:
    return host.require_runtime().kernel


def status(host: Any, chat_id: str) -> dict[str, Any]:
    return manager(host).status(str(chat_id))


def history(
    host: Any, chat_id: str, *, after_sequence: int = 0, limit: int = 100,
    tail: int | None = None, labels: bool = False,
) -> dict[str, Any]:
    extra = {"tail": int(tail)} if tail is not None else {}
    if labels:
        extra["labels"] = True
    return manager(host).execution_history(
        str(chat_id),
        after_sequence=max(0, int(after_sequence)),
        limit=max(1, min(int(limit), 500)),
        **extra,
    )


async def namespace(
    host: Any, chat_id: str, *, limit: int = 100
) -> dict[str, Any]:
    return await manager(host).bounded_namespace_view(
        str(chat_id), limit=max(1, min(int(limit), 500))
    )


def export_notebook(
    host: Any, chat_id: str, *, after_sequence: int = 0, limit: int = 200
) -> dict[str, Any]:
    return manager(host).export_notebook(
        str(chat_id),
        after_sequence=max(0, int(after_sequence)),
        limit=max(1, min(int(limit), 500)),
    )


async def interrupt(
    host: Any,
    chat_id: str,
    *,
    intent: str = "stop",
    expected_generation: int | None = None,
    expected_execution_id: str | None = None,
) -> dict[str, Any]:
    if expected_generation is None and expected_execution_id is None:
        return await manager(host).interrupt(str(chat_id), intent=intent)
    return await manager(host).interrupt(
        str(chat_id), intent=intent, expected_generation=expected_generation,
        expected_execution_id=expected_execution_id,
    )


async def restart(
    host: Any, chat_id: str, *, reason: str, expected_generation: int | None = None,
) -> dict[str, Any]:
    options = {} if expected_generation is None else {"expected_generation": expected_generation}
    result = await manager(host).restart(str(chat_id), reason="operator_restart", **options)
    return {**result, "requested_reason": str(reason or "kernel_restart")[:512]}


__all__ = [
    "export_notebook",
    "history",
    "interrupt",
    "manager",
    "namespace",
    "restart",
    "status",
]
