"""Run presets for VARIANT-1's chat and headless native execution paths."""

from __future__ import annotations

from session_catalog.profiles import (
    CHAT_GRAPH_REVISION,
    ACTION_SURFACE,
    IPYTHON_SCHEMA_REVISION,
    WORKER_GRAPH_REVISION,
)

from .config import AgentRunConfig


def chat_task_default() -> AgentRunConfig:
    return AgentRunConfig(
        name="chat_task_default",
        source="chat",
        action_surface=ACTION_SURFACE,
        provider_tool_schema_revision=IPYTHON_SCHEMA_REVISION,
        graph_revision=CHAT_GRAPH_REVISION,
        checkpoints=True,
    )


def subagent_v1() -> AgentRunConfig:
    return AgentRunConfig(
        name="subagent_v1",
        source="subagent",
        action_surface=ACTION_SURFACE,
        provider_tool_schema_revision=IPYTHON_SCHEMA_REVISION,
        graph_revision=WORKER_GRAPH_REVISION,
        checkpoints=True,
        max_output_tokens=1024,
    )


def automation_v1() -> AgentRunConfig:
    return AgentRunConfig(
        name="automation_v1",
        source="automation",
        action_surface=ACTION_SURFACE,
        provider_tool_schema_revision=IPYTHON_SCHEMA_REVISION,
        graph_revision=WORKER_GRAPH_REVISION,
        checkpoints=False,
        max_output_tokens=1024,
    )

