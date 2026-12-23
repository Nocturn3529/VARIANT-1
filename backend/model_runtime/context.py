"""Session model-route and context-window policy.

The configured router route is the default for *new* conversations. Existing
branches may pin a route/provider/model in their SQL session state; one turn
binds that immutable snapshot through ``LLMRouter`` so a Settings change cannot
split a request across providers.

Context limits are deliberately fail-closed.  User/provider overrides win,
then a small conservative family catalogue is used.  Unknown cloud models are
reported as unknown to the UI while projection uses a conservative internal
budget instead of pretending the model has a particular public limit.
"""

from __future__ import annotations

import os
from typing import Any


NATIVE_ONLY_ACCOUNTS = frozenset({"opencode-go-workspace", "google-antigravity-native"})
UNKNOWN_CLOUD_BUDGET_TOKENS = 32768
_REASONING_EFFORT_ORDER = (
    "off", "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
)


def ordered_efforts(declared) -> list[str]:
    levels = list(dict.fromkeys(value for value in (declared or ()) if isinstance(value, str) and value))
    return ([value for value in _REASONING_EFFORT_ORDER if value in levels]
            + [value for value in levels if value not in _REASONING_EFFORT_ORDER])


def default_effort(provider: str, efforts: list[str]) -> str:
    if not efforts:
        return ""
    preferences = {"xai": ("low",), "openai-codex": ("max", "xhigh")}
    return next((level for level in preferences.get(provider, ("medium",)) if level in efforts), efforts[0])


def catalog_context_windows(rows: Any) -> dict[str, int]:
    """Exact advertised IDs only; a paid ID is not proof about its free alias."""
    windows = {}
    for row in rows if isinstance(rows, list) else ():
        if not isinstance(row, dict):
            continue
        model = str(row.get("id") or row.get("name") or "").strip()
        if model.startswith("models/"):
            model = model[len("models/"):]
        if not model or len(model) > 512:
            continue
        for key in ("context_length", "context_window", "inputTokenLimit"):
            value = row.get(key)
            if type(value) is int and 0 < value <= 2_147_483_647:
                windows[model] = value
                break
    return windows


def _uint(value: Any) -> int:
    try:
        return max(0, int(value or 0))
    except (TypeError, ValueError, OverflowError):
        return 0


def _cloud_override(router: Any, provider: str, model: str) -> int:
    cfg = getattr(router, "cfg", None)
    cloud = cfg.get("cloud") if isinstance(cfg, dict) else None
    cloud = cloud if isinstance(cloud, dict) else {}
    provider_options = cloud.get("provider_options")
    provider_options = provider_options if isinstance(provider_options, dict) else {}
    options = provider_options.get(provider)
    options = options if isinstance(options, dict) else {}

    candidates = []
    for table in (options.get("context_windows"), cloud.get("context_windows")):
        if not isinstance(table, dict):
            continue
        candidates.extend((
            table.get(model),
            table.get(f"{provider}/{model}"),
            table.get(provider),
        ))
    candidates.extend((
        options.get("context_window_tokens"),
        options.get("context_window"),
    ))
    for value in candidates:
        parsed = _uint(value)
        if parsed:
            return parsed
    return 0


def _known_cloud_limit(provider: str, model: str) -> int:
    """Conservative input-window catalogue for bundled provider defaults.

    Matching is intentionally family based because dated provider aliases are
    common.  Install-specific values belong in ``cloud.context_windows`` and
    override this table.
    """
    name = str(model or "").strip().lower()
    if not name:
        return 0
    if provider == "hermes":
        from .nous_catalog import DEFAULT_MODEL
        if name in {DEFAULT_MODEL, "meituan/longcat-2.5-preview:free"}:
            return 1_048_576
    if str(provider or "").strip().lower() == "openai-codex":
        if name.startswith("gpt-5.6") or name == "gpt-5.5":
            return 272_000
        return 128_000
    if "gemini" in name:
        return 1_048_576
    if "claude" in name:
        return 200_000
    if "gpt-4.1" in name:
        return 1_047_576
    if "gpt-4o" in name or "gpt-4-turbo" in name:
        return 128_000
    if name.startswith("gpt-5"):
        return 400_000
    if "grok" in name:
        return 131_072
    if "deepseek" in name:
        return 65_536
    if any(part in name for part in ("qwen", "kimi", "minimax", "glm-")):
        return 131_072
    return 0


def reasoning_options(router: Any, provider: str, model: str) -> dict:
    resolver = getattr(router, "model_reasoning_options", None)
    options = resolver(provider, model) if callable(resolver) else None
    if isinstance(options, dict):
        return options
    profile_for = getattr(router, "provider_profile", None)
    profile = profile_for(provider) if callable(profile_for) else None
    resolve = getattr(profile, "for_model", None)
    if callable(resolve):
        profile = resolve(model)
    declared = tuple(getattr(profile, "reasoning_efforts", ()) or ())
    resolver = getattr(router, "reasoning_efforts", None)
    if callable(resolver):
        declared = resolver(provider, model)
    efforts = ordered_efforts(declared)
    if provider == "openai-codex" and not str(model or "").lower().startswith("gpt-5.6"):
        efforts = [value for value in efforts if value != "max"]
    default = default_effort(provider, efforts)
    return {"reasoning_efforts": efforts, **({"default_reasoning_effort": default} if default else {})}


def _reasoning_route_fields(router: Any, provider: str, model: str, raw: dict) -> dict:
    options = reasoning_options(router, provider, model)
    efforts = options["reasoning_efforts"]
    requested = str(raw.get("reasoning_effort") or "").strip().lower()
    fields = {}
    if efforts:
        if not options.get("restore_only"):
            fields["reasoning_efforts"] = efforts
        choice = requested if requested in efforts else options.get("default_reasoning_effort")
        if choice:
            fields["reasoning_effort"] = choice
    availability = getattr(router, "nous_model_available", None)
    cold = provider == "hermes" and callable(availability) and availability(model) is None
    if cold and not efforts and requested:
        fields["reasoning_effort"] = requested
    if (cold or options.get("reasoning_toggle")) and isinstance(raw.get("reasoning_enabled"), bool):
        fields["reasoning_enabled"] = raw["reasoning_enabled"]
    return fields


def normalize_model_route(
    router: Any,
    route: dict | None = None,
    *,
    mode: str | None = None,
    provider: str | None = None,
    model: str | None = None,
) -> dict:
    raw = route if isinstance(route, dict) else {}
    if "_local_attachment_v1" in raw:
        raise LocalAttachmentUnavailable()
    selected_mode = str(mode or raw.get("mode") or getattr(router, "mode", "local"))
    selected_mode = selected_mode.strip().lower()
    if selected_mode not in {"local", "cloud"}:
        selected_mode = "local"
    if selected_mode == "local":
        local_model = str(model or raw.get("model") or _loaded_local_model(router))
        return {
            "mode": "local",
            "provider": "local",
            "model": local_model.strip(),
        }

    selected_provider = str(
        provider or raw.get("provider") or getattr(router, "cloud_provider", "")
    ).strip()
    canonical = getattr(router, "_kn", None)
    if callable(canonical):
        try:
            selected_provider = canonical(selected_provider)
        except Exception:
            pass
    selected_model = str(model or raw.get("model") or "").strip()
    if not selected_model:
        getter = getattr(router, "get_cloud_model", None)
        if callable(getter):
            try:
                selected_model = str(getter(selected_provider) or "").strip()
            except Exception:
                selected_model = ""
    selected = {
        "mode": "cloud",
        "provider": selected_provider,
        "model": selected_model,
    }
    selected.update(_reasoning_route_fields(
        router, selected_provider, selected_model, raw,
    ))
    return selected


def model_route_configured(router: Any, route: dict) -> bool | None:
    """Read configuration for this route without probing or changing a connection."""
    if "_local_attachment_v1" in route:
        return False
    if route.get("mode") == "local":
        ready = getattr(router, "engine_ready", None)
        if not isinstance(ready, bool):
            return None
        return ready and local_model_matches(router, route.get("model"))
    configured = getattr(router, "has_cloud_key", None)
    if not callable(configured):
        return None
    try:
        return bool(configured(str(route.get("provider") or "")))
    except Exception:
        return None


class SessionModelRouteUnavailable(RuntimeError):
    user_message = "Could not read this chat's saved model. Retry once the chat store is available."


class LocalAttachmentUnavailable(SessionModelRouteUnavailable):
    user_message = "This chat's local server attachment is unavailable. Choose a model in the model picker to continue."

    def __init__(self):
        super().__init__(self.user_message)


def explicit_attachment_replacement(route: dict) -> bool:
    mode = str(route.get("mode") or "").strip().lower()
    provider = route.get("provider", "")
    model = route.get("model")
    if (
        "_local_attachment_v1" in route
        or not isinstance(model, str) or not model.strip() or not model.isprintable()
        or not isinstance(provider, str) or not provider.isprintable()
    ):
        return False
    if mode == "local":
        return provider.strip().lower() in {"", "local"}
    return (
        mode == "cloud" and provider.strip().lower() not in {"", "local"}
        and len(provider) <= 80 and len(model) <= 300
    )


class WorkerModelRouteUnavailable(SessionModelRouteUnavailable):
    user_message = "Choose a model that can run outside this chat."


def worker_model_route_allowed(route: Any) -> bool:
    if route is None:
        return True
    if not isinstance(route, dict):
        return False
    provider = str(route.get("provider") or "").strip().lower().replace("_", "-")
    return (
        provider not in NATIVE_ONLY_ACCOUNTS
        and route.get("account_id", "") == ""
        and route.get("credential_id", "") == ""
        and "_local_attachment_v1" not in route
        and "expected_account_binding" not in route
        and "account_binding" not in route
    )


def session_model_route(sessions: Any, session_id: str, router: Any, *,
                        pin_default: bool = False, new_chat: bool = False,
                        for_worker: bool = False) -> dict:
    getter = getattr(sessions, "get_model_route", None)
    try:
        stored = getter(session_id) if callable(getter) else None
    except LocalAttachmentUnavailable:
        raise
    except Exception as exc:
        raise SessionModelRouteUnavailable(SessionModelRouteUnavailable.user_message) from exc
    if for_worker and not worker_model_route_allowed(stored):
        raise WorkerModelRouteUnavailable(WorkerModelRouteUnavailable.user_message)
    if new_chat and not stored:
        from model_runtime.new_chat import new_chat_default
        selected, _ = new_chat_default(router)
    else:
        selected = normalize_model_route(router, stored)
    if (pin_default or new_chat) and not stored and callable(getter):
        setter = getattr(sessions, "set_model_route", None)
        if callable(setter) and not setter(session_id, selected):
            raise RuntimeError("Could not save the chat's initial model route")
    return selected


def _loaded_local_model(router: Any) -> str:
    if getattr(router, "inference_runtime_id", "") == "llamacpp":
        path = getattr(getattr(router, "engine", None), "model", "")
        if isinstance(path, str) and path:
            return path
    return str(getattr(router, "model_name", "") or "")


class LocalModelMismatch(ValueError):
    @property
    def user_message(self) -> str:
        return str(self)


def local_model_matches(router: Any, model: str | None) -> bool:
    wanted = str(model or "")
    loaded = _loaded_local_model(router)
    if not wanted or wanted == loaded:
        return True
    if getattr(router, "inference_runtime_id", "") == "llamacpp":
        # Older chat records stored only the GGUF filename.
        if os.path.basename(wanted) == wanted:
            filename = os.path.normcase(wanted)
            if filename != os.path.normcase(os.path.basename(loaded)):
                return False
            from model_runtime.engine_manager import scan_models

            return all(
                os.path.normcase(row["path"]) == os.path.normcase(loaded)
                for row in scan_models(router.data_dir)
                if os.path.normcase(os.path.basename(row["path"])) == filename
            )
        from model_runtime.llama_server import resolve_user_model_path

        selected = resolve_user_model_path(router.data_dir, wanted)
        return os.path.normcase(selected) == os.path.normcase(os.path.normpath(loaded))
    return False


def validate_local_model_route(router: Any, route: dict) -> None:
    """Use the selected weights for local chats, workers, and recovery requests."""
    if "_local_attachment_v1" in route:
        raise LocalAttachmentUnavailable()
    wanted = route.get("model")
    if route.get("mode") != "local" or local_model_matches(router, wanted):
        return
    loaded = _loaded_local_model(router)
    raise LocalModelMismatch(
        f"This request requires local model {wanted!r}. The local engine has {loaded or '(none)'!r}. "
        "Select the required model in the model picker to load it, then retry."
    )


# Kept for existing automation and child-worker callers.
validate_worker_model_route = validate_local_model_route

def session_support_profile(runtime: Any, session_id: str) -> str:
    from agent_engine.session_capabilities import effective_action_surface

    record = runtime.session_runtimes.ensure_runtime(session_id)
    return effective_action_surface(record.identity.action_surface, record)


def model_route_support_coordinates(router: Any, route: dict | None = None) -> dict:
    """Translate a selected route into support-matrix coordinates."""

    selected = normalize_model_route(router, route)
    if selected["mode"] == "local":
        engine = getattr(router, "engine", None)
        adapter = str(
            getattr(engine, "request_adapter", "")
            or f"{getattr(router, 'inference_runtime_id', 'local')}.openai_chat_completions"
        )
        model = str(selected.get("model") or "")
        if getattr(router, "inference_runtime_id", "") == "llamacpp":
            model = os.path.basename(model)
        return {
            "provider": "local",
            "model": model,
            "adapter": adapter,
        }
    provider = str(selected.get("provider") or "")
    profile_for = getattr(router, "provider_profile", None)
    profile = profile_for(provider) if callable(profile_for) else None
    resolve = getattr(profile,"for_model",None)
    if callable(resolve):
        profile = resolve(str(selected.get("model") or ""))
    api_style = getattr(profile, "api_style", "unknown")
    adapter = f"{api_style}.*"
    if provider == "anthropic" and api_style == "anthropic":
        adapter = "anthropic.messages"
    if provider == "gemini" and api_style == "gemini":
        adapter = "gemini.generate_content"
    if provider == "hermes":
        adapter = "openai.chat_completions"
    if provider == "openai-codex":
        adapter = "openai_codex.responses"
    if provider == "xai":
        cloud = getattr(router, "cfg", {}).get("cloud", {}) or {}
        policy = str(
            cloud.get("xai_credential_policy") or "subscription_first"
        ).strip().lower()
        has_oauth = getattr(router, "has_oauth", None)
        oauth_configured = bool(
            callable(has_oauth)
            and policy != "api_key_only"
            and has_oauth("xai")
        )
        if oauth_configured:
            adapter = "xai.responses"
    return {
        "provider": provider,
        "model": str(selected.get("model") or ""),
        "adapter": adapter,
    }


def context_limit_tokens(router: Any, route: dict | None = None) -> int:
    selected = normalize_model_route(router, route)
    if selected["mode"] == "local":
        engine = getattr(router, "engine", None)
        limit = _uint(getattr(engine, "ctx_size", 0))
        if limit:
            return limit
        cfg = getattr(router, "cfg", None)
        local = cfg.get("local") if isinstance(cfg, dict) else None
        return _uint((local or {}).get("ctx_size")) or 8192
    provider = selected["provider"]
    model = selected["model"]
    catalog = getattr(router, "_model_context_windows", {})
    advertised = _uint((catalog.get(provider) or {}).get(model)) if isinstance(catalog, dict) else 0
    return _cloud_override(router, provider, model) or advertised or _known_cloud_limit(provider, model)


def projection_budget_tokens(router: Any, route: dict | None = None) -> int:
    selected = normalize_model_route(router, route)
    limit = context_limit_tokens(router, selected)
    if limit:
        return limit
    return UNKNOWN_CLOUD_BUDGET_TOKENS if selected["mode"] == "cloud" else 8192


__all__ = [
    "UNKNOWN_CLOUD_BUDGET_TOKENS",
    "context_limit_tokens",
    "normalize_model_route",
    "model_route_configured",
    "model_route_support_coordinates",
    "projection_budget_tokens",
    "session_model_route",
]
