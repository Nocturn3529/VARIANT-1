"""
VARIANT-1 LLM router — stable route facade and cloud control plane.

Composition (issue #9):
  - ``llm_router_config`` — load/save + mode/sampling helpers
  - ``llm_local_stream`` — llama-server streaming (LocalEngineClient surface)
  - ``llm_cloud_stream`` — provider HTTP streams + cloud-only failover
  - ``llm_usage`` — token/usage normalization + observe_usage
  - ``llm_manifest_bus`` — post-adapter request-receipt store/publish
  - ``model_runtime.message_graph`` — canonical graph → provider payload
  - ``model_runtime.request_manifest`` — privacy-safe final-wire receipts
    (observer only; never mutates the request)

``LLMRouter`` owns user-selected mode routing, credentials/OAuth, engine
lifecycle, and the public ``stream()`` entry. It never changes between local
and cloud after a request starts. Provider wire formats and manifest mining
stay out of this file.
"""

from copy import deepcopy
from contextlib import aclosing

import asyncio
from contextlib import contextmanager
from contextvars import ContextVar
import inspect
import os
import time

import httpx

from llm_profiles import complete, complete_turn  # noqa: F401 — public facade
from llm_router_config import (
    apply_local_model as _cfg_apply_local_model,
    apply_mode as _cfg_apply_mode,
    check_runtime_selection as _cfg_check_runtime_selection,
    save_config as _cfg_save_config,
    provider_recovery_config as _cfg_provider_recovery,
)
from llm_local_stream import (
    build_local_template_payload as _build_local_template_payload,
    call_local as _local_call_local,
    render_local_messages as _render_local_messages,
)
from model_runtime.llama_server import LlamaServer, LocalEngineError
from model_runtime.external_runtime import ExternalOpenAIRuntime
from model_runtime.runtime_catalog import (
    configure_runtime as _configure_inference_runtime,
    runtime_config as _inference_runtime_config,
    selected_runtime_id as _selected_inference_runtime_id,
    set_selected_runtime as _set_selected_inference_runtime,
)
from model_providers import CredentialLease, CredentialPoolStore, RETIRED_GOOGLE_OAUTH_PROVIDERS, custom_authority, default_registry
from model_runtime import recovery_authority
from model_runtime.context import NATIVE_ONLY_ACCOUNTS as _NATIVE_ONLY_ACCOUNTS
from model_runtime.telemetry import LocalInferenceTelemetry
from observability.cloud_usage import CloudUsageTelemetry
from model_runtime.request_manifest import begin_model_call, end_model_call
from model_runtime.prompt_cache import resolve_prompt_cache_identity
from llm_usage import (
    current_usage_observer,
    normalize_manifest_usage,
    observe_usage,  # noqa: F401 — public facade
)
from llm_usage import current_usage_category
from llm_manifest_bus import ModelRequestManifestBus
from llm_stream_diagnostics import (
    StreamDiagnostics,
    counting_tool_sink,
    log_finish_reason,
)
from session_catalog.support import SupportMatrix, validate_tool_projection
from model_runtime.secret_egress import SecretEgressBlocked, SecretEgressFirewall

from llm_cloud_stream import (
    call_cloud as _cloud_call_cloud,
)
from model_runtime.provider_recovery import (
    ROUTE_SCOPE, RouteScope, RecoveryCooldowns, normalize_recovery_config,
)


_BOUND_MODEL_ROUTE: ContextVar[dict | None] = ContextVar(
    "variant1_bound_model_route", default=None)

_NATIVE_OAUTH_PROVIDERS = frozenset({
    "openai-codex", "xai", "minimax-oauth", "minimax-oauth-cn",
    "google-antigravity",
})
_MINIMAX_OAUTH_PROVIDERS = frozenset({"minimax-oauth", "minimax-oauth-cn"})


def _enabled_local_reasoning_budget(cfg: dict) -> int:
    """Configured positive thinking cap, or -1 for explicit unrestricted mode."""

    raw = (cfg.get("local", {}) or {}).get("reasoning_budget", -1)
    try:
        value = int(raw)
    except (TypeError, ValueError, OverflowError):
        value = -1
    return max(-1, value)


class LLMRouter:
    """Single model interface with a user-selected local or cloud route."""
    supports_provider_recovery = True

    def __init__(self, cfg: dict, app_root: str, config_path: str = None,
                 data_dir: str = None):
        self.cfg = cfg
        self._config_baseline = deepcopy(cfg) if config_path else None
        self.app_root = app_root
        self.data_dir = data_dir or app_root
        self.config_path = config_path
        self._recovery_cooldowns = RecoveryCooldowns()
        self._recovery_credential_revisions: dict[str, int] = {}
        self._model_context_windows: dict[str, dict[str, int]] = {}
        self._nous_models: dict[str, dict] | None = None
        self._openrouter_models: dict[str, dict] | None = None
        self._nous_catalog_at = 0.0
        self._nous_catalog_lock = asyncio.Lock()
        from model_runtime.opencode_console import OpenCodeConsole
        self.opencode_console = OpenCodeConsole(app_root, self.data_dir)
        self.mode = cfg.get("mode", "local")
        self.sampling = cfg.get("sampling", {})
        self.engine = self.build_inference_runtime(
            _selected_inference_runtime_id(cfg), require_configured=False)
        config_dir = os.path.dirname(config_path) if config_path else None
        self.provider_registry = default_registry(app_root, config_dir)
        from model_providers.custom_endpoints import (
            endpoint_records,
            register_endpoints,
        )
        register_endpoints(self.provider_registry, endpoint_records(self.cfg))
        self.credential_pools = CredentialPoolStore(
            self.cfg, self._kn, self._save_cloud_credentials)
        self._oauth_refresh_locks: dict[str, asyncio.Lock] = {}
        self._oauth_revisions: dict[str, int] = {}
        self.engine.reasoning_budget = _enabled_local_reasoning_budget(cfg)
        usage_path = os.path.join(os.path.dirname(config_path), "cloud_usage.json") if config_path else None
        self._cloud_usage = CloudUsageTelemetry(usage_path)
        self._inference = LocalInferenceTelemetry()
        self._inference_sink = None
        self._inference_last_emit = 0.0
        usage_ledger = None
        ledger_failed = False
        if data_dir is not None:
            try:
                from model_runtime.usage_ledger import ModelUsageLedger
                usage_ledger = ModelUsageLedger(os.path.join(self.data_dir, "data", "model-usage.sqlite3"))
            except Exception:
                ledger_failed = True
        self._manifest_bus = ModelRequestManifestBus(usage_ledger=usage_ledger)
        self._manifest_bus.ledger_failures += int(ledger_failed)
        self._support_matrix = self._read_support_matrix()
        self._model_secret_resolvers = []
        self._secret_egress_firewall = SecretEgressFirewall(
            known_secret_resolver=self._known_model_secrets,
        )

    def _record_usage(self, provider: str, prompt_tokens=0, completion_tokens=0,
                      total_tokens=None, *, model="", raw_usage=None,
                      inference_time_s=None, manifest_ref=None, latency_ms=None,
                      ttft_ms=None, prefill_tps=None, generation_tps=None):
        provider = self._kn(provider or self.cloud_provider or "unknown")
        pricing = (self.cfg.get("cloud", {}) or {}).get("pricing", {})
        if manifest_ref and hasattr(self, "_manifest_bus"):
            raw_usage = self._manifest_bus.cumulative_usage(manifest_ref, raw_usage)
        event = self._cloud_usage.record(
            provider, model, prompt_tokens, completion_tokens, total_tokens,
            raw_usage=raw_usage, custom_pricing=pricing,
            inference_time_s=inference_time_s,
            runtime_id=(self.inference_runtime_id if provider == "local" else ""),
            latency_ms=latency_ms, ttft_ms=ttft_ms,
            prefill_tps=prefill_tps, generation_tps=generation_tps)
        observer = current_usage_observer()
        if observer is not None:
            try:
                observed = dict(event or {})
                observed["call_category"] = current_usage_category()
                observer(observed)
            except Exception:
                pass
        normalized = None
        try:
            normalized = normalize_manifest_usage(
                provider,
                prompt_tokens,
                completion_tokens,
                total_tokens,
                raw_usage=raw_usage,
            )
            normalized["call_category"] = current_usage_category()
            if isinstance(event, dict) and normalized.get("cost_usd") is None:
                if event.get("cost_kind") == "exact":
                    normalized["cost_usd"] = event.get("cost_usd")
                    if normalized["cost_usd"] is not None:
                        normalized["reported_fields"].append("cost_usd")
                elif event.get("cost_kind") == "estimated":
                    normalized["estimated_cost_usd"] = event.get("cost_usd")
            self._patch_model_request_manifest_usage(manifest_ref, normalized)
        except Exception:
            pass
        charge = getattr(manifest_ref, "goal_usage", None)
        if charge is not None and normalized is not None:
            try:
                charge.settle(normalized)
            except Exception:
                import logging
                logging.getLogger(__name__).exception("Goal usage could not be recorded")

    def _record_usage_outcome(self, provider: str, model: str, *, status="error",
                              latency_ms=None):
        provider = self._kn(provider or self.cloud_provider or "unknown")
        return self._cloud_usage.record_outcome(
            provider,
            model,
            status=status,
            latency_ms=latency_ms,
            runtime_id=(self.inference_runtime_id if provider == "local" else ""),
        )

    def _observe_usage_performance(self, provider: str, model: str, **metrics):
        provider = self._kn(provider or self.cloud_provider or "unknown")
        return self._cloud_usage.observe_performance(provider, model, **metrics)

    def _observe_cloud_response(self, provider, model, response, error=""):
        self._cloud_usage.observe_response(
            self._kn(provider), model, getattr(response, "status_code", 0),
            getattr(response, "headers", {}), error=error)

    def usage_snapshot(self) -> dict:
        cloud = self.cfg.get("cloud", {}) or {}
        return self._cloud_usage.snapshot(
            budget_usd=cloud.get("monthly_budget_usd"),
            active_provider=self._kn(self.cloud_provider))

    def model_usage_snapshot(self, days=30) -> dict:
        return self._cloud_usage.model_usage_snapshot(days=days)

    def set_inference_telemetry_sink(self, sink) -> None:
        """Receive local inference snapshots; the sink may be sync or async."""
        self._inference_sink = sink

    def inference_snapshot(self) -> dict:
        snapshot = self._inference.snapshot(
            model=self.model_name, engine_ready=self.engine_ready)
        return self._with_inference_runtime(snapshot)

    def _with_inference_runtime(self, snapshot: dict) -> dict:
        engine = self.engine
        return {
            **(snapshot or {}),
            "runtime_id": str(getattr(engine, "runtime_id", "llamacpp")),
            "runtime_name": str(getattr(engine, "display_name", "llama.cpp")),
            "runtime_managed": bool(getattr(engine, "managed", True)),
            "runtime_endpoint": str(getattr(engine, "base_url", "") or ""),
        }

    async def _publish_inference(self, snapshot: dict = None, *, force=False) -> None:
        if not snapshot or self._inference_sink is None:
            return
        now = time.monotonic()
        if not force and now - self._inference_last_emit < 0.25:
            return
        self._inference_last_emit = now
        snapshot = self._with_inference_runtime({
            **snapshot,
            "model": self.model_name or snapshot.get("model", ""),
            "engine_ready": self.engine_ready,
        })
        try:
            result = self._inference_sink(snapshot)
            if inspect.isawaitable(result):
                await result
        except Exception:
            pass

    def set_model_request_manifest_sink(self, sink) -> None:
        """Receive privacy-safe, post-adapter request receipts."""
        self._manifest_bus.set_sink(sink)

    @staticmethod
    def _api_key_configured(profile, records):
        saved = any(row.get("enabled", True) for row in records) if profile.name in {"anthropic", "gemini"} else bool(records)
        return saved or any(os.environ.get(var) for var in profile.env_vars)

    def _read_support_matrix(self):
        native_keys = []
        for name in ("anthropic", "gemini"):
            profile = self.provider_registry.get(name)
            if profile and self._api_key_configured(profile, self.credential_pools.records(name)):
                native_keys.append(name)
        return SupportMatrix.from_config(self.cfg, native_api_keys=native_keys,
                                         go_profile=self.provider_registry.get("opencode-go"))

    def _save_cloud_credentials(self):
        matrix = self._read_support_matrix()
        saved = self.save_config()
        if saved:
            self._support_matrix = matrix
        return saved

    def refresh_support_matrix(self) -> dict:
        """Reload operator qualification after an explicit config change."""
        self._support_matrix = self._read_support_matrix()
        return self._support_matrix.public_snapshot()

    def replace_support_matrix(self, rules: list[dict]) -> dict:
        """Atomically persist an explicit operator qualification/revocation set."""
        from session_catalog.profiles import ACTION_SURFACE, canonical_action_surface

        if not isinstance(rules, list) or len(rules) > 200:
            raise ValueError("support matrix must be a list of at most 200 rules")
        clean: list[dict] = []
        allowed_status = {"qualified", "canary", "developer", "unqualified", "revoked"}
        for index, raw in enumerate(rules):
            if not isinstance(raw, dict):
                raise ValueError(f"support rule {index} must be an object")
            profile = canonical_action_surface(raw.get("profile") or "")
            status = str(raw.get("status") or "unqualified").strip().lower()
            if profile != ACTION_SURFACE or status not in allowed_status:
                raise ValueError(f"support rule {index} has an invalid profile/status")
            clean.append({
                "profile": profile,
                "provider": str(raw.get("provider") or "*").strip(),
                "model": str(raw.get("model") or "*").strip(),
                "adapter": str(raw.get("adapter") or "*").strip(),
                "status": status,
                "evidence": str(raw.get("evidence") or "").strip()[:2000],
            })
        old = list((
            ((self.cfg.get("action_surface") or self.cfg.get("astb") or {}).get("support_matrix"))
            or ()
        ))
        self.cfg.setdefault("action_surface", {})["support_matrix"] = clean
        try:
            self.save_config(strict=True)
            return self.refresh_support_matrix()
        except Exception:
            self.cfg.setdefault("action_surface", {})["support_matrix"] = old
            self.refresh_support_matrix()
            raise

    def register_model_secret_resolver(self, resolver) -> None:
        """Register a host-owned source of plaintext values for exact redaction."""
        if callable(resolver) and resolver not in self._model_secret_resolvers:
            self._model_secret_resolvers.append(resolver)

    def _known_model_secrets(self) -> list[tuple[str, str]]:
        """Resolve managed credentials only for the in-memory sanitation pass."""
        from security import secretstore

        rows: list[tuple[str, str]] = []
        for profile in self.provider_registry.list():
            provider = self._kn(profile.name)
            for record in self.credential_pools.records(provider):
                try:
                    value = secretstore.decrypt(str(record.get("secret") or ""))
                except Exception:
                    value = ""
                if value:
                    rows.append((f"provider.{provider}", value))
            for env_name in profile.env_vars:
                value = os.environ.get(env_name) or ""
                if value:
                    rows.append((f"env.{env_name}", value))
            if provider == "opencode-go":
                token = self.get_oauth_access_token(provider)
                if token:
                    rows.append(("oauth.opencode-go.access_token", token))
        for provider, oauth in (self.cfg.get("cloud", {}).get("oauth") or {}).items():
            if not isinstance(oauth, dict):
                continue
            for field in ("access_token", "refresh_token", "client_secret"):
                try:
                    value = secretstore.decrypt(str(oauth.get(field) or ""))
                except Exception:
                    value = ""
                if value:
                    rows.append((f"oauth.{provider}.{field}", value))
            if (
                provider == "openai-codex"
                and oauth.get("auth_flow") == "codex_cli"
                and oauth.get("managed_external") is True
            ):
                value = self.get_oauth_access_token(provider)
                if value:
                    rows.append(("oauth.openai-codex.external_access", value))
        for provider in self.credential_pools.pool_names():
            if any(profile.name == provider or self._kn(profile.name) == provider
                   for profile in self.provider_registry.list()):
                continue
            for record in self.credential_pools.records(provider):
                try:
                    value = secretstore.decrypt(str(record.get("secret") or ""))
                except Exception:
                    value = ""
                if value:
                    rows.append((f"pool.{provider}", value))
        for resolver in tuple(self._model_secret_resolvers):
            extra = resolver() or ()
            for item in extra:
                if isinstance(item, (tuple, list)) and len(item) == 2 and item[1]:
                    rows.append((str(item[0] or "host"), str(item[1])))
        return rows

    def prepare_cloud_payload(self, payload: dict, *, provider: str, model: str) -> dict:
        from observability.trace_events import record_trace_event

        try:
            projection = self._secret_egress_firewall.project(payload)
        except SecretEgressBlocked as error:
            record_trace_event(
                "model:egress", status="blocked", provider=provider, model=model,
                finding_count=len(error.findings),
            )
            raise
        record_trace_event(
            "model:egress", status="accepted", provider=provider, model=model,
            known_replacements=projection.known_replacements,
            redacted_history_fields=projection.redacted_history_fields,
        )
        return projection.payload

    def validate_model_request(
        self,
        *,
        provider: str,
        model: str,
        adapter: str,
        tools: list | None,
        internal_projection: bool = False,
    ) -> dict:
        from session_catalog.support import current_action_surface

        profile, schema_revision = current_action_surface()
        if internal_projection:
            if tools:
                raise TypeError("internal model projections cannot expose action tools")
        else:
            validate_tool_projection(profile, schema_revision, tools)
        rule = self._support_matrix.validate(
            profile=profile,
            provider=provider,
            model=model,
            adapter=adapter,
        )
        return {
            "profile": profile,
            "provider_schema_revision": schema_revision,
            "status": rule.status,
            "evidence": rule.evidence,
        }

    def model_request_manifest_snapshot(self, *, manifest_id: str = "") -> dict:
        """Return the bounded in-memory receipt window; no prompt content is stored.

        When ``manifest_id`` is set, return only that receipt (or an empty
        items list). This is the inspector drill-down path — still metadata
        only, never an exact payload reference.
        """
        return self._manifest_bus.snapshot(manifest_id=manifest_id)

    async def _record_model_request_manifest(self, manifest: dict) -> None:
        """Durably record the request before I/O and enqueue its display receipt."""
        route = manifest.get("route") or {}
        bound = self.bound_model_route()
        if (route.get("provider") == "local" and isinstance(bound, dict)
                and bound.get("mode") == "local" and bound.get("model")):
            from core_invariants import canonical_digest
            # Keep GGUF file paths out of exported inference receipts.
            manifest = {**manifest, "route": {**route, "local_model_pin": canonical_digest(bound["model"])}}
        if (route.get("provider") == "hermes" and isinstance(bound, dict)
                and bound.get("provider") == "hermes" and route.get("model") == bound.get("model")):
            from model_runtime.context import normalize_model_route
            selected = normalize_model_route(self, bound)
            fields = {key: selected[key] for key in ("reasoning_effort", "reasoning_efforts", "reasoning_enabled")
                      if key in selected}
            manifest = {**manifest, "route": {**route, **fields}}
        await self._manifest_bus.record(manifest)

    def _patch_model_request_manifest_usage(
        self, manifest_ref, normalized_usage: dict,
    ) -> None:
        """Patch and republish the exact bounded request receipt, fail-open."""
        self._manifest_bus.patch_usage(manifest_ref, normalized_usage)

    def _patch_model_request_manifest_terminal(self, manifest_ref, *, outcome, duration_s=None):
        identity = self._manifest_bus.manifest_id_from_ref(manifest_ref)
        self._manifest_bus.submit_ledger(lambda: self._manifest_bus.usage_ledger.patch_terminal(
            identity, outcome=outcome, duration_s=duration_s))
        charge = getattr(manifest_ref, "goal_usage", None)
        if charge is not None:
            charge.settle()

    def _patch_model_request_manifest_partial_usage(self, manifest_ref, raw_usage):
        cumulative = self._manifest_bus.cumulative_usage(manifest_ref, raw_usage)
        normalized = normalize_manifest_usage("", raw_usage=cumulative)
        for field in ('input_tokens', 'output_tokens', 'total_tokens', 'prompt_token_volume', 'uncached_input_tokens', 'token_volume'):
            basis = {'prompt_token_volume': 'input_tokens', 'uncached_input_tokens': 'input_tokens', 'token_volume': 'total_tokens'}.get(field, field)
            if basis not in normalized['reported_fields']:
                normalized[field] = None
        identity = self._manifest_bus.manifest_id_from_ref(manifest_ref)
        self._manifest_bus.submit_partial_usage(identity, normalized)
        charge = getattr(manifest_ref, "goal_usage", None)
        if charge is not None:
            charge.observe_partial(normalized)

    def _patch_model_request_stream(self, manifest_ref, value):
        self._manifest_bus.patch_stream_diagnostics(manifest_ref, value)

    def _patch_model_request_manifest_response(
        self, manifest_ref, metadata: dict,
    ) -> None:
        """Attach allowlisted provider-returned identity metadata."""
        self._manifest_bus.patch_response_metadata(manifest_ref, metadata)

    @property
    def mode(self) -> str:
        bound = _BOUND_MODEL_ROUTE.get()
        if isinstance(bound, dict) and bound.get("mode") in {"local", "cloud"}:
            return str(bound["mode"])
        return getattr(self, "_mode", "local")

    @mode.setter
    def mode(self, value: str) -> None:
        self._mode = str(value or "local")

    @contextmanager
    def bind_model_route(self, route: dict | None, *, allow_recovery: bool = True):
        """Pin route/provider/model for the current async turn.

        ``ContextVar`` isolation means Settings may change process defaults
        without changing an already-running request or its helper calls.
        """
        token = self.push_model_route(route, allow_recovery=allow_recovery)
        try:
            yield _BOUND_MODEL_ROUTE.get()
        finally:
            self.reset_model_route(token)

    def bound_model_route(self) -> dict | None:
        route = _BOUND_MODEL_ROUTE.get()
        return dict(route) if isinstance(route, dict) else None

    def push_model_route(self, route: dict | None, *, allow_recovery: bool = True):
        """Low-level token API for turn runners with an existing ``finally``."""
        from model_runtime.context import normalize_model_route

        from llm_recovery import initial_effective_route
        primary = normalize_model_route(self, route)
        if primary.get("provider") in _NATIVE_ONLY_ACCOUNTS:
            raise LocalEngineError("This account needs the native host. Choose a different model to continue here.")
        if primary.get("provider") in RETIRED_GOOGLE_OAUTH_PROVIDERS:
            raise LocalEngineError("This Google sign-in was removed. Choose a model in the picker.")
        policy = _cfg_provider_recovery(self.cfg)
        scope = RouteScope(primary, policy, allow_recovery, authority=self.cfg.get(recovery_authority.FIELD))
        scope_token = ROUTE_SCOPE.set(scope)
        try:
            effective = dict(initial_effective_route(self, primary, policy, allow_recovery))
            scope.effective = effective
            if getattr(self, "supports_provider_recovery", False) is True:
                scope.router = self
                scope.primary_identity = self.recovery_wire_identity(primary)
                scope.effective_identity = self.recovery_wire_identity(effective)
            route_token = _BOUND_MODEL_ROUTE.set(effective)
        except BaseException:
            ROUTE_SCOPE.reset(scope_token)
            raise
        return route_token, scope_token

    @staticmethod
    def reset_model_route(token) -> None:
        if isinstance(token, tuple):
            _BOUND_MODEL_ROUTE.reset(token[0])
            ROUTE_SCOPE.reset(token[1])
        else:
            _BOUND_MODEL_ROUTE.reset(token)

    def recovery_scope(self):
        return ROUTE_SCOPE.get()

    def provider_recovery_policy(self):
        return _cfg_provider_recovery(self.cfg)

    def clear_provider_recovery_cooldown(self, provider):
        name = self._kn(provider)
        if name == "lmstudio":
            from model_runtime.provider_accounts import invalidate_account
            invalidate_account(self, name)
        if not hasattr(self, "_recovery_credential_revisions"):
            self._recovery_credential_revisions = {}
        if not hasattr(self, "_recovery_cooldowns"):
            self._recovery_cooldowns = RecoveryCooldowns()
        self._recovery_credential_revisions[name] = self._recovery_credential_revisions.get(name, 0) + 1
        self._recovery_cooldowns.clear_provider(name)

    @contextmanager
    def temporary_model_route(self, route):
        from llm_recovery import normalize_recovery_route
        token = _BOUND_MODEL_ROUTE.set(normalize_recovery_route(self, route))
        try:
            yield
        finally:
            _BOUND_MODEL_ROUTE.reset(token)

    def promote_effective_route(self, route):
        from llm_recovery import normalize_recovery_route
        normalized = normalize_recovery_route(self, route)
        scope = self.recovery_scope()
        if scope is not None and scope.router is self and scope.effective is not None:
            scope.effective.clear()
            scope.effective.update(normalized)
            scope.effective_identity = self.recovery_wire_identity(normalized)
            _BOUND_MODEL_ROUTE.set(scope.effective)
        else:
            _BOUND_MODEL_ROUTE.set(normalized)

    def recovery_wire_identity(self, route):
        from session_projection import projection_model_route
        return projection_model_route(self, None, "", selected=route)

    def restore_recovery_checkpoint(self, saved):
        """Restore an allowed route, or require portable wire input on mismatch."""
        from llm_recovery import normalize_recovery_route, normalized_routes, _note
        from model_runtime.context import validate_worker_model_route
        scope = self.recovery_scope()
        if scope is None or scope.router is not self or not isinstance(saved, dict):
            return
        scope.force_portable = bool(saved.get("force_portable"))
        try:
            effective = normalize_recovery_route(self, saved["effective"])
            validate_worker_model_route(self, effective)
            if (saved.get("schema") != "variant1.model-recovery-state.v1"
                    or saved.get("primary_identity") != self.recovery_wire_identity(scope.primary)
                    or saved.get("effective_identity") != self.recovery_wire_identity(effective)):
                raise ValueError("checkpoint wire identity changed")
            if effective != scope.primary:
                allowed = normalized_routes(self, scope.policy["fallback_routes"])
                if (not scope.allow_recovery or effective not in allowed
                        or not recovery_authority.allowed(self, scope)):
                    raise ValueError("checkpoint fallback is not currently configured")
            self.promote_effective_route(effective)
            _note("checkpoint_route_restored", provider=effective["provider"], model=effective["model"])
        except (KeyError, TypeError, ValueError):
            scope.force_portable = True
            _note("checkpoint_wire_portable", provider=scope.primary["provider"], model=scope.primary["model"])

    def configure_provider_recovery(self, policy):
        normalized = normalize_recovery_config(policy)
        updates = {"provider_recovery": normalized,
                   recovery_authority.FIELD: recovery_authority.approval(self, normalized)}
        staged = {**self.cfg, **updates}
        explicit = dict(updates)
        if (self.cfg.get("cloud") or {}).get(recovery_authority.LEGACY_FIELD):
            explicit["cloud"] = {recovery_authority.LEGACY_FIELD: ""}
            staged["cloud"] = {**self.cfg["cloud"], **explicit["cloud"]}
        if self.save_config(strict=True, staged=staged, explicit=explicit) is False:
            raise OSError("Provider recovery configuration was not saved")
        if "cloud" in explicit:
            self.cfg["cloud"].update(explicit["cloud"])
        self.cfg.update(updates)
        return normalized

    def context_limit_tokens(self, route: dict | None = None) -> int:
        from model_runtime.context import context_limit_tokens

        return context_limit_tokens(self, route or self.bound_model_route())

    def projection_budget_tokens(self, route: dict | None = None) -> int:
        from model_runtime.context import projection_budget_tokens

        return projection_budget_tokens(self, route or self.bound_model_route())

    def save_config(self, *, strict: bool = False, staged: dict | None = None,
                    explicit: dict | None = None) -> bool:
        return _cfg_save_config(
            self.config_path, self.cfg if staged is None else staged,
            strict=strict, baseline=self._config_baseline, explicit=explicit,
        )

    @property
    def inference_runtime_id(self) -> str:
        return str(getattr(self.engine, "runtime_id", "llamacpp") or "llamacpp")

    def _commit_inference_settings(self, staged: dict, reviewed: dict) -> None:
        if self.config_path and not self.save_config(
            strict=True, staged=staged, explicit={"inference": reviewed},
        ):
            raise RuntimeError("Could not save inference settings.")
        self.cfg["inference"] = staged["inference"]
        if not self.config_path:
            self.save_config()

    def _check_runtime_selection(self, runtime_id: str) -> None:
        _cfg_check_runtime_selection(self.config_path, self._config_baseline, runtime_id)

    def configure_inference_runtime(self, runtime_id: str, updates: dict) -> dict:
        runtime_id = str(runtime_id).strip().lower()
        staged = deepcopy(self.cfg)
        configured = _configure_inference_runtime(staged, runtime_id, updates)
        self._commit_inference_settings(staged, {"runtimes": {runtime_id: configured}})
        return configured

    def build_inference_runtime(self, runtime_id: str, *, require_configured=True):
        runtime_id = str(runtime_id or "llamacpp").strip().lower()
        if runtime_id == "llamacpp":
            return LlamaServer(
                self.cfg.get("local", {}), self.app_root, self.data_dir,
            )
        source = _inference_runtime_config(self.cfg, runtime_id)
        if require_configured and not (source.get("endpoint") and source.get("model")):
            raise ValueError("configure an endpoint and served model before selecting this runtime")
        return ExternalOpenAIRuntime(runtime_id, self.cfg)

    def commit_inference_runtime(self, runtime_id: str, engine) -> None:
        self._commit_runtime(runtime_id, engine, None)

    def _commit_runtime(self, runtime_id: str, engine, prepared: dict | None) -> None:
        staged = deepcopy(self.cfg)
        _set_selected_inference_runtime(staged, runtime_id)
        selected = staged["inference"]["runtime"]
        if prepared is not None:
            staged["inference"].setdefault("runtimes", {})[selected] = prepared
        self._commit_inference_settings(staged, {"runtime": selected})
        self.engine = engine
        self.engine.reasoning_budget = _enabled_local_reasoning_budget(self.cfg)

    def commit_default_model_route(self, mode: str, *, provider: str = "", model: str = "") -> None:
        with self.credential_pools.staged_configuration() as staged:
            if not _cfg_apply_mode(staged.cfg, mode):
                raise ValueError("Invalid model mode")
            explicit = {"mode": mode}
            cloud = staged.cfg.setdefault("cloud", {})
            if provider:
                provider = self._kn(provider)
                if not self.provider_registry.get(provider):
                    raise ValueError(f"unknown model provider: {provider}")
                if model and provider == "ollama":
                    from model_runtime.ollama_cloud import require_cloud_model_id

                    model = require_cloud_model_id(model)
                selected = {"provider": provider}
                if model:
                    selected[f"{provider}_model"] = model
                cloud.update(selected)
                explicit["cloud"] = selected
            if not self.save_config(strict=True, staged=staged.cfg, explicit=explicit):
                raise RuntimeError("The default model was not saved.")
        self.mode = mode

    @property
    def local_prewarm(self) -> bool:
        """Keep the local engine loaded even when the active route is cloud."""
        return bool((self.cfg.get("local", {}) or {}).get("prewarm", False))

    def set_local_prewarm(self, on: bool) -> None:
        self.cfg.setdefault("local", {})["prewarm"] = bool(on)
        self.save_config()

    def wants_local_engine(self) -> bool:
        """Whether routing policy currently needs a ready local engine."""
        return self.mode == "local" or self.local_prewarm

    @property
    def reasoning(self) -> bool:
        return True

    @property
    def cloud_provider(self) -> str:
        bound = _BOUND_MODEL_ROUTE.get()
        if isinstance(bound, dict) and bound.get("provider") not in {None, "", "local"}:
            return self._kn(str(bound["provider"]))
        return self._kn((self.cfg.get("cloud", {}) or {}).get("provider", "anthropic"))

    def set_local_model(
        self,
        model_path: str,
        mmproj_path: str = "",
        *,
        strict: bool = False,
    ) -> bool:
        _cfg_apply_local_model(self.cfg, model_path, mmproj_path)
        return self.save_config(strict=strict)

    def _kn(self, provider: str) -> str:
        native_id = str(provider or "").strip().lower().replace("_", "-")
        if native_id in _NATIVE_ONLY_ACCOUNTS or native_id.startswith("custom-"):
            return native_id
        name = self.provider_registry.canonical_name(provider)
        return "google-antigravity" if name in {"google-ai", "antigravity"} else name

    def provider_profile(self, provider: str = None):
        """Resolved profile, including safe per-install declarative overrides."""
        name = self._kn(provider or self.cloud_provider)
        if name in _NATIVE_ONLY_ACCOUNTS:
            return None
        profile = self.provider_registry.get(name)
        if profile is None:
            return None
        options = ((self.cfg.get("cloud", {}) or {}).get("provider_options", {}) or {}).get(name) or {}
        return profile.with_overrides(options.get("profile") if isinstance(options, dict) else None)

    def provider_options(self, provider: str = None) -> dict:
        name = self._kn(provider or self.cloud_provider)
        value = ((self.cfg.get("cloud", {}) or {}).get("provider_options", {}) or {}).get(name) or {}
        return dict(value) if isinstance(value, dict) else {}

    def set_provider_options(self, provider: str, updates: dict) -> None:
        name = self._kn(provider)
        if not self.provider_registry.get(name):
            raise ValueError(f"unknown model provider: {name}")
        if not isinstance(updates, dict):
            raise ValueError("provider options must be an object")
        if name in {"ollama", "hermes", "openai-codex"} and (
            "base_url" in updates
            or (
                isinstance(updates.get("profile"), dict)
                and "base_url" in updates["profile"]
            )
        ):
            display = {
                "ollama": "Ollama Desktop Cloud",
                "hermes": "Hermes Agent",
                "openai-codex": "OpenAI Codex OAuth",
            }[name]
            endpoint_kind = (
                "fixed loopback credential-bound endpoint"
                if name in {"ollama", "hermes"}
                else "fixed credential-bound endpoint"
            )
            raise ValueError(
                f"{display} uses a {endpoint_kind}; its base URL "
                "cannot be overridden"
            )
        if name.startswith("custom-") and (
            updates.get("profile", {}) != {} or
            ("base_url" in updates and updates["base_url"] != custom_authority.target(self.cfg, name))
        ):
            raise ValueError(custom_authority.NEW_ID)
        allowed = {"base_url", "profile"}
        row = self.cfg.setdefault("cloud", {}).setdefault("provider_options", {}).setdefault(name, {})
        for key in allowed:
            if key in updates:
                row[key] = updates[key]
        self.save_config()

    def provider_base_url(self, provider: str, lease: CredentialLease = None, *, api_style: str = "") -> str:
        name = self._kn(provider)
        if lease is not None and name.startswith("custom-"):
            return custom_authority.lease_target(self, name, lease)
        if name == "opencode-go" and (lease.source == "oauth" if lease else self.oauth_required_for_route(name)):
            from model_runtime.opencode_console import inference_base
            if not api_style:
                api_style = self.provider_profile(name).for_model(self.get_cloud_model(name)).api_style
            return inference_base(api_style)
        if name == "ollama":
            from model_runtime.ollama_cloud import OLLAMA_CLOUD_OPENAI_BASE

            return OLLAMA_CLOUD_OPENAI_BASE
        if name == "hermes":
            from model_runtime.hermes_proxy import HERMES_PROXY_OPENAI_BASE

            return HERMES_PROXY_OPENAI_BASE
        if name == "openai-codex":
            from openai_codex_oauth import (
                CODEX_RESPONSES_BASE,
                validate_codex_base_url,
            )

            return validate_codex_base_url(CODEX_RESPONSES_BASE)
        if name == 'google-antigravity':
            from google_ai_oauth import BASE_URL
            return BASE_URL
        profile = self.provider_profile(name)
        if name in _MINIMAX_OAUTH_PROVIDERS and lease is not None and lease.source == "oauth":
            return str(profile.base_url).rstrip("/")
        options = self.provider_options(name)
        legacy_env = {
            "anthropic": "VARIANT1_ANTHROPIC_BASE", "openai": "VARIANT1_OPENAI_BASE",
            "xai": "VARIANT1_XAI_BASE", "nvidia": "VARIANT1_NVIDIA_BASE",
            "gemini": "VARIANT1_GEMINI_BASE",
        }
        base = str((lease.base_url if lease else "") or options.get("base_url") or
                   os.environ.get(legacy_env.get(name, ""), "") or
                   (profile.base_url if profile else "")).rstrip("/")
        if name == "xai" and lease is not None and lease.source == "oauth":
            try:
                from xai_oauth import validate_xai_https_url
                return validate_xai_https_url(base, label="xAI subscription base URL")
            except Exception as exc:
                raise LocalEngineError(str(exc)) from exc
        return base

    def list_provider_info(self) -> list[dict]:
        from model_runtime.provider_accounts import account_snapshot
        items = []
        for profile in self.provider_registry.list():
            name = profile.name
            records = self.credential_pools.public_records(name)
            api_key_configured = self._api_key_configured(profile, records)
            configured = self.has_cloud_key(name)
            if name.startswith("custom-"):
                api_key_configured = api_key_configured and configured
            else:
                configured = configured or profile.auth_style == "optional"
            item = profile.public_dict(
                configured=configured, credential_count=len(records),
                model=self.get_cloud_model(name), base_url=self.provider_base_url(name))
            auth_methods = []
            if name in _NATIVE_OAUTH_PROVIDERS or name in {"hermes", "opencode-go"}:
                auth_methods.append("oauth")
            if profile.env_vars:
                auth_methods.append("api_key")
            if name.startswith("custom-"):
                auth_methods.append("custom")
            elif (
                profile.auth_style == "optional"
                and not profile.env_vars
                and name in {"hermes", "ollama", "lmstudio"}
            ):
                auth_methods.append("external")
            item.update({
                "connection": account_snapshot(self, name),
                "auth_methods": auth_methods,
                "api_key_configured": api_key_configured,
                "credential_env_vars": list(profile.env_vars),
                "origin": self.provider_registry.origin(name),
                "credential_strategy": self.credential_pools.strategy(name),
                "base_url_editable": not name.startswith("custom-") and name not in {
                    "ollama", "hermes", "lmstudio", "openai-codex", "google-antigravity", *_MINIMAX_OAUTH_PROVIDERS,
                },
                "custom": name.startswith("custom-"),
            })
            items.append(item)
        return items

    def list_custom_endpoints(self) -> list[dict]:
        from model_providers.custom_endpoints import endpoint_records

        rows = []
        for row in endpoint_records(self.cfg):
            provider = row["id"]
            credentials = self.credential_pools.public_records(provider)
            rows.append({
                **row,
                "is_current": self.mode == "cloud" and self.cloud_provider == provider,
                "has_api_key": bool(credentials),
                "credential_count": len(credentials),
            })
        return rows

    async def validate_custom_endpoint(self, value: dict) -> dict:
        from model_providers.custom_endpoints import normalize_endpoint

        row = normalize_endpoint(value, require_model=False)
        if not row["discover_models"]:
            return {"ok": True, "reachable": None, "discovery_skipped": True,
                    "base_url": row["base_url"], "models": list(dict.fromkeys([row["model"], *row["models"]])) if row["model"] else row["models"],
                    "latency_ms": 0, "message": "Configuration is valid; model discovery is disabled."}
        key = custom_authority.validation_key(self, value, row)
        headers = {"Accept": "application/json"}
        if key:
            headers["Authorization"] = f"Bearer {key}"
        started = time.monotonic()
        url = f"{row['base_url'].rstrip('/')}/models"
        try:
            async with httpx.AsyncClient(
                timeout=httpx.Timeout(20.0, connect=8.0),
                follow_redirects=False,
                trust_env=False,
            ) as client:
                response = await client.get(url, headers=headers)
            response.raise_for_status()
            payload = response.json()
            source = payload.get("data") if isinstance(payload, dict) else payload
            models = []
            for item in source if isinstance(source, list) else ():
                model = (
                    str(item.get("id") or item.get("name") or "").strip()
                    if isinstance(item, dict) else str(item or "").strip()
                )
                if model and model not in models:
                    models.append(model)
                if len(models) >= 500:
                    break
            return {
                "ok": True,
                "reachable": True,
                "base_url": row["base_url"],
                "models": models,
                "latency_ms": int((time.monotonic() - started) * 1000),
                "message": (
                    f"Endpoint is reachable; found {len(models)} model(s)."
                    if models else "Endpoint is reachable."
                ),
            }
        except Exception as exc:
            status = int(getattr(getattr(exc, "response", None), "status_code", 0) or 0)
            return {
                "ok": False,
                "reachable": bool(status),
                "base_url": row["base_url"],
                "models": [],
                "latency_ms": int((time.monotonic() - started) * 1000),
                "status_code": status,
                "message": "The endpoint did not return a usable model list.",
            }

    @contextmanager
    def _custom_endpoint_update(self):
        with self.credential_pools.staged_configuration() as staged:
            registry = self.provider_registry.copy()
            yield staged, registry
            if not self.save_config(strict=True, staged=staged.cfg):
                raise RuntimeError("Custom endpoint settings could not be saved.")
            self.provider_registry = registry
            self.mode = staged.cfg.get("mode", self.mode)

    def save_custom_endpoint(self, value: dict) -> dict:
        from model_providers.custom_endpoints import profile_for_endpoint

        raw = dict(value) if isinstance(value, dict) else {}
        with self._custom_endpoint_update() as (staged, registry):
            row, next_rows = custom_authority.planned_rows(staged.cfg, raw)
            if registry.canonical_name(row["id"]) != row["id"]:
                raise ValueError(custom_authority.NEW_ID)
            cloud = staged.cfg.setdefault("cloud", {})
            cloud["custom_endpoints"] = next_rows
            cloud[f"{row['id']}_model"] = row["model"]
            context_windows = cloud.setdefault("context_windows", {})
            for key in tuple(context_windows):
                if key.startswith(f"{row['id']}/"):
                    context_windows.pop(key, None)
            if row["context_length"]:
                context_windows[f"{row['id']}/{row['model']}"] = row["context_length"]
            registry.register(
                profile_for_endpoint(row),
                origin={"kind": "custom_endpoint", "name": row["name"]},
            )
            if raw.get("make_default") is True:
                cloud["provider"] = row["id"]
                _cfg_apply_mode(staged.cfg, "cloud")
            key = str(raw.get("api_key") or "").strip()
            if key:
                staged.replace(
                    row["id"], key,
                    label=str(raw.get("credential_label") or "Endpoint key"),
                )
        return next(
            item for item in self.list_custom_endpoints()
            if item["id"] == row["id"]
        )

    def activate_custom_endpoint(self, endpoint_id: str) -> dict:
        endpoint_id = self._kn(endpoint_id)
        row = next(
            (item for item in self.list_custom_endpoints()
             if item["id"] == endpoint_id),
            None,
        )
        if row is None:
            raise ValueError("unknown custom endpoint")
        with self._custom_endpoint_update() as (staged, _registry):
            cloud = staged.cfg.setdefault("cloud", {})
            cloud["provider"] = endpoint_id
            cloud[f"{endpoint_id}_model"] = row["model"]
            _cfg_apply_mode(staged.cfg, "cloud")
        return {**row, "is_current": True}

    def remove_custom_endpoint(self, endpoint_id: str) -> bool:
        from model_providers.custom_endpoints import endpoint_id as normalized_id

        endpoint_id = self._kn(endpoint_id)

        def keep(row):
            return not isinstance(row, dict) or normalized_id(row.get("id"), row.get("name")) != endpoint_id

        rows = self.cfg.get("cloud", {}).get("custom_endpoints", [])
        if not isinstance(rows, list) or all(keep(row) for row in rows):
            return False
        with self._custom_endpoint_update() as (staged, registry):
            cloud = staged.cfg.setdefault("cloud", {})
            cloud["custom_endpoints"] = [row for row in cloud["custom_endpoints"] if keep(row)]
            cloud.setdefault(custom_authority.RETIRED, {})[custom_authority.fingerprint(endpoint_id)] = True
            cloud.pop(f"{endpoint_id}_model", None)
            for key in tuple((cloud.get("context_windows") or {})):
                if str(key).startswith(f"{endpoint_id}/"):
                    cloud["context_windows"].pop(key, None)
            for section in (
                "credential_pools", "credential_revisions", "pool_strategies", "pool_cursors",
                "provider_options", "keys",
            ):
                block = cloud.get(section)
                if isinstance(block, dict):
                    block.pop(endpoint_id, None)
            fallbacks = cloud.get("fallback_chain")
            if isinstance(fallbacks, list):
                cloud["fallback_chain"] = [
                    item for item in fallbacks if self._kn(item) != endpoint_id
                ]
            if self._kn(cloud.get("provider")) == endpoint_id:
                cloud["provider"] = "anthropic"
                _cfg_apply_mode(staged.cfg, "local")
            registry.unregister(endpoint_id)
            staged.clear_runtime_status(endpoint_id)
        return True

    def list_cloud_credentials(self, provider: str) -> list[dict]:
        return self.credential_pools.public_records(provider)

    def _require_writable_provider(self, provider: str) -> None:
        if self._kn(provider) in _NATIVE_ONLY_ACCOUNTS:
            raise ValueError("Manage this account in the native host.")

    def add_cloud_credential(self, provider: str, secret: str, **fields) -> dict:
        self._require_writable_provider(provider)
        result = self.credential_pools.add(provider, secret, **fields)
        self.clear_provider_recovery_cooldown(provider)
        return result

    def replace_cloud_credential(self, provider: str, secret: str) -> dict:
        self._require_writable_provider(provider)
        profile = self.provider_profile(provider)
        label = f"{profile.display_name} API key" if profile else "API key"
        result = self.credential_pools.replace(provider, secret, label=label)
        self.clear_provider_recovery_cooldown(provider)
        return result

    def clear_cloud_credentials(self, provider: str) -> bool:
        self._require_writable_provider(provider)
        result = self.credential_pools.clear(provider)
        self.clear_provider_recovery_cooldown(provider)
        return result

    def remove_cloud_credential(self, provider: str, credential_id: str) -> bool:
        if self.provider_profile(provider) is None:
            raise ValueError(f"unknown model provider: {provider}")
        result = self.credential_pools.remove(provider, credential_id)
        if result:
            self.clear_provider_recovery_cooldown(provider)
        return result

    def set_cloud_credential_enabled(
        self, provider: str, credential_id: str, enabled: bool,
    ) -> bool:
        if self.provider_profile(provider) is None:
            raise ValueError(f"unknown model provider: {provider}")
        result = self.credential_pools.set_enabled(provider, credential_id, enabled)
        if result:
            self.clear_provider_recovery_cooldown(provider)
        return result

    def set_cloud_credential_priority(
        self, provider: str, credential_id: str, priority: int,
    ) -> bool:
        if self.provider_profile(provider) is None:
            raise ValueError(f"unknown model provider: {provider}")
        result = self.credential_pools.set_priority(provider, credential_id, priority)
        if result:
            self.clear_provider_recovery_cooldown(provider)
        return result

    def set_cloud_credential_strategy(self, provider: str, strategy: str) -> None:
        if self.provider_profile(provider) is None:
            raise ValueError(f"unknown model provider: {provider}")
        self.credential_pools.set_strategy(provider, strategy)
        self.clear_provider_recovery_cooldown(provider)

    def get_fallback_chain(self) -> list[str]:
        chain = (self.cfg.get("cloud", {}) or {}).get("fallback_chain") or []
        out = []
        for item in chain if isinstance(chain, list) else []:
            name = self._kn(item)
            if name and name not in out and self.provider_registry.get(name):
                out.append(name)
        return out

    def set_fallback_chain(self, providers: list[str]) -> None:
        if not isinstance(providers, list):
            raise ValueError("fallback chain must be a list")
        chain = []
        for item in providers:
            name = self._kn(item)
            if not self.provider_registry.get(name):
                raise ValueError(f"unknown model provider: {item}")
            if name != self.cloud_provider and name not in chain:
                chain.append(name)
        update = {"fallback_chain": chain,
                  recovery_authority.LEGACY_FIELD: recovery_authority.legacy_approval(self, chain)}
        staged = {**self.cfg, "cloud": {**(self.cfg.get("cloud") or {}), **update}}
        if self.config_path and not self.save_config(strict=True, staged=staged, explicit={"cloud": update}):
            raise OSError("Fallback settings were not saved")
        self.cfg.setdefault("cloud", {}).update(update)

    def has_cloud_key(self, provider: str) -> bool:
        name = self._kn(provider)
        if name in _NATIVE_ONLY_ACCOUNTS or name in RETIRED_GOOGLE_OAUTH_PROVIDERS:
            return False
        if name.startswith("custom-"):
            return custom_authority.usable(self, name)
        if name in {"anthropic", "gemini"}:
            profile = self.provider_profile(name)
            return bool(profile and self._api_key_configured(profile, self.credential_pools.records(name)))
        if self.has_oauth(name):
            return True
        if self.credential_pools.records(provider):
            return True
        profile = self.provider_profile(provider)
        if profile and profile.auth_style == "optional":
            return True
        return any(os.environ.get(name) for name in (profile.env_vars if profile else ()))

    def cloud_route_ready(self, *, require_vision: bool = False) -> bool:
        _, chain = recovery_authority.legacy_chain(self)
        providers = [self.cloud_provider, *chain]
        for provider in dict.fromkeys(providers):
            profile = self.provider_profile(provider)
            if profile and (not require_vision or profile.supports_vision) and self.has_cloud_key(provider):
                return True
        return False

    def _oauth_rec(self, provider: str) -> dict:
        name = self._kn(provider)
        if name in RETIRED_GOOGLE_OAUTH_PROVIDERS or name in _NATIVE_ONLY_ACCOUNTS or name in {"anthropic", "gemini"}:
            return {}
        return ((self.cfg.get("cloud", {}) or {}).get("oauth", {}) or {}).get(name) or {}

    def has_oauth(self, provider: str) -> bool:
        rec = self._oauth_rec(provider)
        if self._kn(provider) == "opencode-go" and rec.get("console_profile"):
            return self.opencode_console.directory(rec["console_profile"]).is_dir()
        if (
            self._kn(provider) == "openai-codex"
            and rec.get("auth_flow") == "codex_cli"
            and rec.get("managed_external") is True
        ):
            try:
                from openai_codex_oauth import codex_cli_status

                return bool(codex_cli_status().get("connected"))
            except Exception:
                return False
        return bool(rec.get("access_token") or rec.get("refresh_token"))

    def get_oauth_access_token(self, provider: str) -> str:
        rec = self._oauth_rec(provider)
        if self._kn(provider) == "opencode-go" and rec.get("console_profile"):
            token = self.opencode_console.cached(rec["console_profile"])
            return token.value if token else ""
        if (
            self._kn(provider) == "openai-codex"
            and rec.get("auth_flow") == "codex_cli"
            and rec.get("managed_external") is True
        ):
            try:
                from openai_codex_oauth import load_codex_cli_tokens

                return load_codex_cli_tokens().access_token
            except Exception as e:
                print(
                    f"[router] Codex-managed OAuth token unavailable: {e}",
                    flush=True,
                )
                return ""
        expires_at = int(rec.get("expires_at") or 0)
        if expires_at and expires_at <= int(time.time()):
            return ""
        from security.secretstore import decrypt
        enc = rec.get("access_token") or ""
        if not enc:
            return ""
        try:
            return decrypt(enc)
        except Exception as e:
            print(f"[router] oauth token decrypt failed for {provider}: {e}", flush=True)
            return ""

    def set_oauth_tokens(self, provider: str, *, client_id: str = None,
                         access_token: str = None, refresh_token: str = None,
                         token_type: str = None, scope: str = None,
                         expires_at: int = None, auth_flow: str = None,
                         account_id: str = None,
                         project_id: str = None, account_tier: str = None,
                         managed_external: bool = None, console_profile: str = None,
                         console_models: dict = None, console_reasoning: dict = None,
                         replace: bool = False):
        """Upsert the OAuth record for a provider. Only the fields passed are
        changed (mirrors credential-pool persistence), so a refresh that returns
        just a new access token keeps the existing refresh token."""
        from security.secretstore import encrypt
        self._require_writable_provider(provider)
        oauth = self.cfg.setdefault("cloud", {}).setdefault("oauth", {})
        name = self._kn(provider)
        import copy
        previous = copy.deepcopy(oauth.get(name))
        previous_revision = self._oauth_revisions.get(name, 0)
        rec = {} if replace else copy.deepcopy(previous or {})
        if client_id is not None:
            rec["client_id"] = client_id
        if access_token is not None:
            rec["access_token"] = encrypt(access_token) if access_token else ""
        if refresh_token is not None:
            rec["refresh_token"] = encrypt(refresh_token) if refresh_token else ""
        if token_type is not None:
            rec["token_type"] = token_type or "Bearer"
        if scope is not None:
            rec["scope"] = scope
        if expires_at is not None:
            rec["expires_at"] = int(expires_at)
        if auth_flow is not None:
            rec["auth_flow"] = str(auth_flow or "").strip()
        if account_id is not None:
            rec["account_id"] = str(account_id or "").strip()
        if project_id is not None:
            rec['project_id'] = str(project_id or '').strip()
        if account_tier is not None:
            rec['account_tier'] = str(account_tier or '').strip()
        if managed_external is not None:
            rec["managed_external"] = bool(managed_external)
        if console_profile is not None:
            rec["console_profile"] = console_profile
        if console_models is not None:
            rec["console_models"] = console_models
        if console_reasoning is not None:
            rec["console_reasoning"] = console_reasoning
        oauth[name] = rec
        self._oauth_revisions[name] = previous_revision + 1
        try:
            if self.save_config() is False:
                raise OSError('OAuth credentials could not be saved.')
        except BaseException:
            if previous is None:
                oauth.pop(name, None)
            else:
                oauth[name] = previous
            self._oauth_revisions[name] = previous_revision
            raise
        self.refresh_support_matrix()
        self.credential_pools.clear_runtime_status(name, "oauth")
        if replace or any(rec.get(key) != (previous or {}).get(key) for key in ("account_id", "project_id", "auth_flow")):
            self.clear_provider_recovery_cooldown(name)

    def set_opencode_connection(self, profile_id: str, rows: list[dict]) -> None:
        from model_runtime.context import catalog_context_windows
        from model_runtime.reasoning_catalog import catalog_reasoning
        provider = self.provider_profile("opencode-go")
        models = {row["id"]: provider.for_model(row["id"]).api_style for row in rows}
        reasoning = {row["id"]: safe for row in rows
                     if (safe := catalog_reasoning(row.get("reasoning"))) is not None}
        previous = self._oauth_rec("opencode-go")
        changed_account = previous.get("console_profile") != profile_id
        if (changed_account or previous.get("console_models") != models
                or previous.get("console_reasoning", {}) != reasoning):
            self.set_oauth_tokens("opencode-go", console_profile=profile_id, console_models=models,
                                  console_reasoning=reasoning, auth_flow="console_cli",
                                  managed_external=True, replace=changed_account)
        self._model_context_windows["opencode-go"] = catalog_context_windows(rows)

    def oauth_account_id(self, provider: str) -> str:
        return str(self._oauth_rec(provider).get("account_id") or "").strip()

    def oauth_required_for_route(self, provider: str) -> bool:
        name = self._kn(provider)
        if name in _MINIMAX_OAUTH_PROVIDERS or name == 'google-antigravity':
            return True
        if not self._oauth_rec(name):
            return False
        if name == "opencode-go":
            return bool(self._oauth_rec(name).get("console_profile"))
        if name == "openai-codex":
            return True
        if name == "xai":
            policy = str(
                (self.cfg.get("cloud", {}) or {}).get("xai_credential_policy")
                or "subscription_first"
            ).strip().lower()
            return policy in {"subscription_first", "subscription_only"}
        return False

    def invalidate_oauth_access_token(self, provider: str) -> None:
        """Discard one rejected access generation while preserving refresh."""

        name = self._kn(provider)
        rec = self._oauth_rec(name)
        if name == "opencode-go" and rec.get("console_profile"):
            self.opencode_console.tokens.pop(rec["console_profile"], None)
            self.credential_pools.clear_runtime_status(name, "oauth")
            return
        if not rec or (
            name == "openai-codex"
            and rec.get("auth_flow") == "codex_cli"
            and rec.get("managed_external") is True
        ):
            self.credential_pools.clear_runtime_status(name, "oauth")
            return
        rec["access_token"] = ""
        rec["expires_at"] = 0
        self.save_config()
        self.credential_pools.clear_runtime_status(name, "oauth")

    def clear_oauth(self, provider: str):
        self._require_writable_provider(provider)
        name = self._kn(provider)
        previous_revision = self._oauth_revisions.get(name, 0)
        oauth = (self.cfg.get("cloud", {}) or {}).get("oauth", {})
        if isinstance(oauth, dict):
            previous = oauth.pop(name, None)
            self._oauth_revisions[name] = previous_revision + 1
            try:
                if self.save_config() is False:
                    raise OSError('OAuth disconnect could not be saved.')
            except BaseException:
                if previous is not None:
                    oauth[name] = previous
                self._oauth_revisions[name] = previous_revision
                raise
        self.refresh_support_matrix()
        self.credential_pools.clear_runtime_status(name, "oauth")
        self.clear_provider_recovery_cooldown(name)

    def oauth_status(self, provider: str) -> dict:
        """Non-secret status for the UI/CLI: connected? which client? when it
        expires? Never returns token material."""
        import time
        name = self._kn(provider)
        if name in _NATIVE_ONLY_ACCOUNTS or name in RETIRED_GOOGLE_OAUTH_PROVIDERS:
            stored = bool((self.cfg.get("cloud", {}).get("oauth") or {}).get(name))
            return {"provider": name, "stored": stored, "connected": False}
        if self._kn(provider) == "hermes":
            checked = getattr(self, "_provider_account_checks", {}).get("hermes", {})
            return {"provider": "hermes", "connected": checked.get("state") == "ready" and time.time() - checked.get("checked_at", 0) < 300,
                    "managed_external": True, "source": "hermes", "refresh_managed_by": "Hermes"}
        rec = self._oauth_rec(provider)
        if name == "opencode-go" and rec.get("console_profile"):
            saved = self.has_oauth(name)
            token = self.opencode_console.cached(rec["console_profile"])
            return {"provider": name, "stored": True, "connected": saved, "usable": bool(token),
                    "needs_refresh": not saved, "managed_external": True, "source": "opencode_console",
                    "refresh_managed_by": "OpenCode Console", "expires_at": token.expires_at if token else 0}
        if (
            name == "openai-codex"
            and rec.get("auth_flow") == "codex_cli"
            and rec.get("managed_external") is True
        ):
            from openai_codex_oauth import codex_cli_status

            return {
                "provider": name,
                **codex_cli_status(),
                "client_id_set": bool(rec.get("client_id")),
                "scope": "",
                "token_type": "Bearer",
                "transport": "responses",
                "adapter": "openai_codex.responses",
                "source": "codex_cli",
            }
        now = int(time.time())
        exp = int(rec.get("expires_at") or 0)
        has_access = bool(rec.get("access_token"))
        has_refresh = bool(rec.get("refresh_token"))
        expired = bool(exp and exp <= now)
        return {
            "provider": name,
            "stored": bool(has_access or has_refresh),
            "connected": bool(has_refresh or (has_access and not expired)),
            "usable": bool(has_access and not expired),
            "needs_refresh": bool(has_refresh and (not has_access or expired)),
            "client_id_set": bool(rec.get("client_id")),
            "expires_at": exp,
            "expires_in": max(0, exp - now) if exp else 0,
            "scope": rec.get("scope", ""),
            "token_type": rec.get("token_type", "Bearer"),
            "auth_flow": rec.get("auth_flow") or "",
            "managed_external": bool(rec.get("managed_external")),
            "account_id_present": bool(rec.get("account_id")),
            "project_id_present": bool(rec.get('project_id')),
            "account_tier": str(rec.get('account_tier') or ''),
            "transport": (
                "responses" if name in {"xai", "openai-codex"}
                else "anthropic" if name in _MINIMAX_OAUTH_PROVIDERS
                else "gemini" if name == 'google-antigravity' else ""
            ),
            "adapter": (
                "openai_codex.responses" if name == "openai-codex"
                else "xai.responses" if name == "xai"
                else "minimax_oauth.anthropic" if name in _MINIMAX_OAUTH_PROVIDERS
                else "google_ai.generate_content" if name == 'google-antigravity' else ""
            ),
            "source": "variant1",
        }

    async def ensure_oauth_fresh(self, provider: str, *, skew: int = None) -> bool:
        name = self._kn(provider)
        if name.startswith("custom-"):
            custom_authority.profile_target(self, name)
            return False
        lock = self._oauth_refresh_locks.setdefault(name, asyncio.Lock())
        async with lock:
            return await self._ensure_oauth_fresh_locked(name, skew=skew)

    async def _ensure_oauth_fresh_locked(
        self, provider: str, *, skew: int = None,
    ) -> bool:
        """Refresh the stored OAuth access token if it's missing or about to
        expire. Best-effort: on failure the stale/absent token is left in place
        and the ensuing request surfaces the real error. Returns True when a
        usable (fresh-enough) access token is present afterward.

        xAI SuperGrok tokens are short-lived (~6h); Hermes uses a 1h early
        refresh skew so long-idle sessions stay warm.
        """
        import time as _time
        name = self._kn(provider)
        rec = self._oauth_rec(provider)
        if not rec:
            return False
        revision = self._oauth_revisions.get(name, 0)
        admitted_record = dict(rec)

        def still_owned():
            return (self._oauth_revisions.get(name, 0) == revision
                    and self._oauth_rec(name) == admitted_record)
        if name == "opencode-go" and rec.get("console_profile"):
            from model_runtime.opencode_console import ConsoleError
            profile = rec["console_profile"]
            try:
                await self.opencode_console.access(profile, skew=60 if skew is None else skew)
            except (ConsoleError, OSError, ValueError):
                self.opencode_console.tokens.pop(profile, None)
                return False
            if not still_owned():
                self.opencode_console.tokens.pop(profile, None)
                return False
            return True
        if (
            name == "openai-codex"
            and rec.get("auth_flow") == "codex_cli"
            and rec.get("managed_external") is True
        ):
            try:
                import openai_codex_oauth

                await openai_codex_oauth.ensure_codex_cli_fresh(
                    skew=120 if skew is None else skew
                )
                return still_owned()
            except Exception as e:
                print(
                    f"[router] Codex-managed OAuth refresh failed: {e}",
                    flush=True,
                )
                return False
        if skew is None:
            skew = 3600 if name == "xai" else 120
        exp = int(rec.get("expires_at") or 0)
        have_access = bool(rec.get("access_token"))
        if have_access and exp and exp - skew > int(_time.time()):
            return True
        refresh_enc = rec.get("refresh_token") or ""
        if not refresh_enc:
            return bool(
                have_access
                and (not exp or exp > int(_time.time()))
            )
        if name not in _NATIVE_OAUTH_PROVIDERS:
            return have_access
        try:
            from security.secretstore import decrypt
            if name == "xai":
                import xai_oauth

                cfg = xai_oauth.XaiOAuthConfig.from_env(
                    client_id=rec.get("client_id", "")
                )
                tok = await xai_oauth.refresh(cfg, decrypt(refresh_enc))
            elif name == 'google-antigravity':
                import google_ai_oauth
                tok = await google_ai_oauth.refresh(decrypt(refresh_enc))
            elif name in _MINIMAX_OAUTH_PROVIDERS:
                import minimax_oauth

                tok = await minimax_oauth.refresh(name, decrypt(refresh_enc))
            else:
                import openai_codex_oauth

                tok = await openai_codex_oauth.refresh(decrypt(refresh_enc))
        except Exception as e:
            print(f"[router] {name} oauth refresh failed: {e}", flush=True)
            return still_owned() and bool(
                have_access and (not exp or exp > int(_time.time()))
            )
        if not still_owned():
            return False
        self.set_oauth_tokens(
            name,
            access_token=tok.access_token,
            refresh_token=(tok.refresh_token or None),
            token_type=tok.token_type,
            scope=tok.scope or rec.get("scope", ""),
            expires_at=tok.expires_at,
            auth_flow=rec.get("auth_flow") or "",
            account_id=getattr(tok, "account_id", "") or rec.get("account_id", ""),
            managed_external=False,
        )
        return True

    def get_cloud_model(self, provider: str = None) -> str:
        p = self._kn(provider or self.cloud_provider)
        bound = _BOUND_MODEL_ROUTE.get()
        if isinstance(bound, dict):
            bound_provider = self._kn(str(bound.get("provider") or ""))
            bound_model = str(bound.get("model") or "").strip()
            if bound_model and p == bound_provider:
                return bound_model
        model_key = f"{p}_model"
        selected = (self.cfg.get("cloud", {}) or {}).get(model_key, "") or ""
        if p == "opencode-go" and not selected:
            models = self._oauth_rec(p).get("console_models") or {}
            if "gpt-6-luna" in models:
                return "gpt-6-luna"
        profile = self.provider_profile(p)
        return selected or (profile.default_model if profile else "")

    def model_reasoning_rule(self, profile, model: str) -> dict:
        """Apply the first matching install rule, then the exact advertised model contract."""
        from model_runtime.request_policy import matching_reasoning_rule
        from model_runtime.reasoning_catalog import reasoning_contract
        rule = matching_reasoning_rule(profile, model)
        name = getattr(profile, "name", "")
        options = ((self.cfg.get("cloud") or {}).get("provider_options") or {}).get(name) or {}
        if not name or (rule and "reasoning_model_rules" in (options.get("profile") or {})):
            return dict(rule)
        if name == "hermes":
            return self._nous_models.get(model, rule) if self._nous_models is not None else dict(rule)
        if name == "openrouter":
            if self._openrouter_models is not None:
                return self._openrouter_models.get(model, {"efforts": (), "effort_field": ""})
            return {**rule, "default_effort": "", "restore_only": True, "toggle": True,
                    "efforts": ("off", "none", *profile.reasoning_efforts), "off_field": "reasoning.enabled"}
        advertised = None
        if name == "opencode-go":
            stored = self._oauth_rec(name).get("console_reasoning")
            if isinstance(stored, dict):
                advertised = stored.get(model)
        return {**rule, **reasoning_contract(profile, model, advertised)}

    def model_reasoning_options(self, provider: str, model: str) -> dict:
        from model_runtime.context import default_effort, ordered_efforts
        name = self._kn(provider or self.cloud_provider)
        profile = self.provider_profile(name)
        selected = str(model or self.get_cloud_model(name) or "")
        rule = self.model_reasoning_rule(profile, selected)
        efforts = ordered_efforts(rule.get("efforts", getattr(profile, "reasoning_efforts", ())))
        if rule.get("effort_field") == "":
            efforts = []
        if name == "openai-codex" and not selected.lower().startswith("gpt-5.6"):
            efforts = [value for value in efforts if value != "max"]
        default = rule.get("default_effort", default_effort(name, efforts))
        options = {"reasoning_efforts": efforts}
        if rule.get("restore_only"):
            options["restore_only"] = True
        if isinstance(rule.get("supported"), bool):
            options["reasoning_supported"] = rule["supported"]
        if default in efforts:
            options["default_reasoning_effort"] = default
        for key, output in (("mandatory", "reasoning_mandatory"), ("default_enabled", "reasoning_default_enabled"),
                            ("toggle", "reasoning_toggle")):
            if isinstance(rule.get(key), bool):
                options[output] = rule[key]
        return options

    def reasoning_efforts(self, provider: str = None, model: str = None) -> tuple[str, ...]:
        return tuple(self.model_reasoning_options(provider, model)["reasoning_efforts"])

    def get_reasoning_effort(self, provider: str = None, model: str = None) -> str:
        """Resolve one session-bound reasoning effort without provider UI state."""
        name = self._kn(provider or self.cloud_provider)
        selected = str(model or self.get_cloud_model(name) or "")
        options = self.model_reasoning_options(name, selected)
        bound = _BOUND_MODEL_ROUTE.get()
        requested = ""
        if (isinstance(bound, dict) and self._kn(str(bound.get("provider") or "")) == name
                and bound.get("model") == selected):
            requested = str(bound.get("reasoning_effort") or "").strip().lower()
        if requested in options["reasoning_efforts"]:
            return requested
        return options.get("default_reasoning_effort", "")

    def _credential_leases(self, provider: str) -> list[CredentialLease]:
        """Ordered credentials: connected OAuth, saved pool, environment, optional auth.

        xAI personal SuperGrok defaults to ``subscription_first``. OpenAI Codex
        is subscription-only and never falls through to API keys or anonymous
        access under this provider identity.
        """
        name = self._kn(provider)
        if name in _NATIVE_ONLY_ACCOUNTS or name in RETIRED_GOOGLE_OAUTH_PROVIDERS:
            return []
        if name.startswith("custom-"):
            base = custom_authority.profile_target(self, name)
            leases = self.credential_pools.leases(name)
            if leases or self.credential_pools.records(name):
                return leases
            anonymous = CredentialLease(name, "anonymous", "No authentication", "", base_url=base, source="anonymous")
            return [anonymous] if self.credential_pools.available(anonymous) else []
        policy = "try_both"
        if name == "xai":
            policy = str(
                (self.cfg.get("cloud", {}) or {}).get("xai_credential_policy")
                or "subscription_first"
            ).strip().lower() or "subscription_first"
        elif name == "openai-codex" or (name == "opencode-go" and self.oauth_required_for_route(name)):
            policy = "subscription_only"
        elif name in _MINIMAX_OAUTH_PROVIDERS or name == 'google-antigravity':
            policy = "subscription_only"
        leases = []
        oauth = self.get_oauth_access_token(name) if policy != "api_key_only" else ""
        if oauth:
            rec = self._oauth_rec(name)
            source = (
                "codex_cli_oauth"
                if name == "openai-codex" and rec.get("auth_flow") == "codex_cli"
                else "oauth"
            )
            lease = CredentialLease(
                name, "oauth", "Subscription", oauth, source=source,
            )
            if self.credential_pools.available(lease):
                leases.append(lease)
        if (
            name == "xai"
            and policy in {"subscription_first", "subscription_only"}
            and bool(self._oauth_rec(name))
        ):
            return leases
        if name == "openai-codex":
            return leases
        if policy != "subscription_only":
            leases.extend(self.credential_pools.leases(name))
        profile = self.provider_profile(name)
        seen = {lease.secret for lease in leases}
        if policy != "subscription_only":
            for env_name in profile.env_vars if profile else ():
                secret = os.environ.get(env_name) or ""
                if secret and secret not in seen:
                    lease = CredentialLease(name, f"env:{env_name}", env_name,
                                            secret, source="environment")
                    if not self.credential_pools.available(lease):
                        continue
                    leases.append(lease)
                    seen.add(secret)
        if profile and profile.auth_style == "optional" and not leases:
            lease = CredentialLease(name, "anonymous", "No authentication", "",
                                    source="anonymous")
            if self.credential_pools.available(lease):
                leases.append(lease)
        return leases

    @staticmethod
    def _provider_headers(profile, key: str) -> dict:
        headers = dict(profile.default_headers or {})
        style = profile.auth_style
        if style in {"x-api-key", "x-goog-api-key"} and key:
            headers[style] = key
        elif style in {"bearer", "optional"} and key:
            headers["Authorization"] = f"Bearer {key}"
        return headers

    @staticmethod
    def _openai_url(base: str, path: str, *, profile=None) -> str:
        base = str(base or "").rstrip("/")
        clean = path.lstrip("/")
        versioned = str(getattr(profile, "versioned_base_url", "") or "").rstrip("/")
        if base.endswith("/v1") or (versioned and base == versioned):
            return f"{base}/{clean}"
        return f"{base}/v1/{clean}"

    def nous_model_available(self, model: str) -> bool | None:
        return model in self._nous_models if self._nous_models is not None else None

    async def _load_nous_catalog(self, *, start_if_needed: bool, refresh: bool):
        from model_runtime.context import catalog_context_windows
        from model_runtime.hermes_proxy import available_model_catalog
        from model_runtime.nous_catalog import reasoning_rules

        async with self._nous_catalog_lock:
            if refresh or self._nous_models is None or time.monotonic() - self._nous_catalog_at >= 300:
                rows = await available_model_catalog(start_if_needed=start_if_needed)
                self._model_context_windows["hermes"] = catalog_context_windows(rows)
                self._nous_models = reasoning_rules(rows)
                self._nous_catalog_at = time.monotonic()
            return self._nous_models

    async def prepare_nous_model(self, model: str) -> None:
        """Refresh capabilities for headless or reopened chats before preparing the request."""
        from model_runtime.hermes_proxy import HermesProxyError
        try:
            await self._load_nous_catalog(start_if_needed=False, refresh=False)
        except HermesProxyError:
            pass
        if self.nous_model_available(model) is False:
            from model_providers import ProviderRequestError
            raise ProviderRequestError("hermes", f"Model {model} is unavailable in the signed-in Nous catalog. "
                                       "Choose an available model for this chat.", status_code=400)

    async def list_cloud_models(
        self,
        provider: str = None,
        *,
        start_if_needed: bool = True,
    ):
        """Fetch available models from the cloud provider's API (for browse/select)."""
        prov = self._kn(provider or self.cloud_provider)
        profile = self.provider_profile(prov)
        if not profile:
            raise LocalEngineError(f"unknown cloud provider: {prov}")
        if prov.startswith("custom-"):
            from model_providers.custom_endpoints import endpoint_records
            endpoint = next((row for row in endpoint_records(self.cfg) if row["id"] == prov), None)
            if endpoint is not None and not endpoint["discover_models"]:
                return list(dict.fromkeys([endpoint["model"], *endpoint["models"]]))
        if prov == "lmstudio":
            from model_runtime.lmstudio import list_models
            return await list_models(self)
        if prov == "ollama":
            from model_runtime.ollama_cloud import (
                OllamaCloudError,
                available_cloud_models,
            )

            try:
                return await available_cloud_models(start_if_needed=start_if_needed)
            except OllamaCloudError as exc:
                raise LocalEngineError(str(exc)) from exc
        if prov == "hermes":
            from model_runtime.hermes_proxy import HermesProxyError

            try:
                models = await self._load_nous_catalog(start_if_needed=start_if_needed, refresh=True)
                return sorted(models)
            except HermesProxyError as exc:
                raise LocalEngineError(str(exc)) from exc
        if prov == "opencode-go" and self.oauth_required_for_route(prov):
            profile_id = self._oauth_rec(prov)["console_profile"]
            from model_runtime.opencode_console import workspace_models
            if not await self.ensure_oauth_fresh(prov):
                raise LocalEngineError("Reconnect OpenCode Console to load your Go models.")
            rows = await workspace_models(self.get_oauth_access_token(prov))
            if self._oauth_rec(prov).get("console_profile") != profile_id:
                raise LocalEngineError("Your OpenCode connection changed. Load the model list again.")
            self.set_opencode_connection(profile_id, rows)
            return sorted(row["id"] for row in rows)
        if prov == 'google-antigravity':
            import google_ai_oauth
            if not await self.ensure_oauth_fresh(prov):
                raise LocalEngineError('Google AI subscription is not connected; sign in from Accounts.')
            leases = self._credential_leases(prov)
            if not leases:
                raise LocalEngineError('Google AI subscription has no usable token.')
            return await google_ai_oauth.list_models(leases[0].secret)
        if prov == "openai-codex":
            import openai_codex_oauth

            if not await self.ensure_oauth_fresh(prov):
                raise LocalEngineError(
                    "OpenAI Codex OAuth is not connected; link Codex or sign in"
                )
            leases = self._credential_leases(prov)
            if not leases:
                raise LocalEngineError(
                    "OpenAI Codex OAuth has no usable access token"
                )
            try:
                return await openai_codex_oauth.list_models(
                    leases[0].secret,
                    account_id=self.oauth_account_id("openai-codex"),
                )
            except openai_codex_oauth.OpenAICodexOAuthError as exc:
                raise LocalEngineError(str(exc)) from exc
        await self.ensure_oauth_fresh(prov)
        leases = self._credential_leases(prov)
        if not leases:
            raise LocalEngineError(f"no API key set for {prov} to list models")
        lease = leases[0]
        key = lease.secret
        base = self.provider_base_url(prov, lease)
        if prov.startswith("custom-") and profile.models_url != f"{base}/models":
            raise ValueError(custom_authority.CHANGED)
        if not base:
            raise LocalEngineError(f"no base URL configured for {prov}")
        try:
            if profile.api_style == "openai":
                url = profile.models_url or self._openai_url(base, "models", profile=profile)
                headers = self._provider_headers(profile, key)
                async with httpx.AsyncClient(timeout=15, trust_env=False) as client:
                    r = await client.get(url, headers=headers)
                    if r.status_code != 200:
                        if prov.startswith("custom-"):
                            raise LocalEngineError(f"list models failed: {r.status_code}")
                        raise LocalEngineError(f"list models failed: {r.status_code} {r.text[:100]}")
                    data = r.json()
                    from model_runtime.context import catalog_context_windows
                    self._model_context_windows[prov] = catalog_context_windows(data.get("data"))
                    if prov == "openrouter":
                        from model_runtime.reasoning_catalog import openrouter_rules
                        self._openrouter_models = openrouter_rules(data.get("data"))
                    ids = [m.get("id") for m in data.get("data", []) if m.get("id")]
                    return sorted(set(ids))
            elif profile.api_style == "anthropic":
                url = profile.models_url or self._openai_url(base, "models", profile=profile)
                headers = self._provider_headers(profile, key)
                headers["anthropic-version"] = "2023-06-01"
                async with httpx.AsyncClient(timeout=15, trust_env=False) as client:
                    r = await client.get(url, headers=headers)
                    if r.status_code != 200:
                        raise LocalEngineError(f"list models failed: {r.status_code}")
                    data = r.json()
                    from model_runtime.context import catalog_context_windows
                    self._model_context_windows[prov] = catalog_context_windows(data.get("data"))
                    ids = [m.get("id") for m in data.get("data", []) if m.get("id")]
                    return sorted(ids)
            elif profile.api_style == "gemini":
                url = f"{base.rstrip('/')}/models"
                headers = self._provider_headers(profile, key)
                async with httpx.AsyncClient(timeout=15, trust_env=False) as client:
                    r = await client.get(url, headers=headers, params={"pageSize": 100})
                    if r.status_code != 200:
                        detail = r.text.replace(key, "[redacted]") if key else r.text
                        raise LocalEngineError(f"list models failed: {r.status_code} {detail[:100]}")
                    data = r.json()
                    from model_runtime.context import catalog_context_windows
                    self._model_context_windows[prov] = catalog_context_windows(data.get("models"))
                    ids = []
                    for m in data.get("models", []):
                        name = m.get("name", "").split("/")[-1]
                        methods = m.get("supportedGenerationMethods", [])
                        if "generateContent" in methods or "streamGenerateContent" in methods:
                            ids.append(name)
                    return sorted(ids)
            else:
                raise LocalEngineError(f"model listing not supported for provider {prov}")
        except LocalEngineError:
            raise
        except Exception as e:
            if profile.api_style == "gemini":
                raise LocalEngineError(f"failed to list {prov} models: {type(e).__name__}") from None
            raise LocalEngineError(f"failed to list {prov} models: {e}")

    @property
    def engine_ready(self) -> bool:
        poll = getattr(self.engine, "poll_process", None)
        if callable(poll):
            poll()
        return bool(self.engine.ready)

    @property
    def model_name(self) -> str:
        model = str(getattr(self.engine, "model", "") or "")
        if not model:
            return ""
        return os.path.basename(model) if self.inference_runtime_id == "llamacpp" else model

    def active_model_name(self, route: str = None) -> str:
        """Human-readable model selected for one routed request."""
        selected = route if route in {"local", "cloud"} else self.mode
        if selected == "cloud":
            provider = self.cloud_provider
            return self.get_cloud_model(provider) or provider
        return self.model_name

    async def start_local(self) -> None:
        await self.engine.start()

    async def stop(self) -> None:
        from model_runtime.lmstudio import shutdown
        await shutdown(self)
        await self._manifest_bus.stop()
        await self.engine.stop()

    def _thinking_enabled(self, reasoning_budget: int = None) -> bool:
        """Whether to enable provider/model thinking for this request.
        ``None`` follows the local runtime policy; ``0`` suppresses it for an
        explicitly lightweight internal request."""
        if reasoning_budget is not None:
            return int(reasoning_budget) != 0
        return bool(self.reasoning)

    async def count_tokens(self, text: str) -> int | None:
        """Exact token count for `text` when the local engine can provide one
        (llama-server /tokenize); None in cloud mode or on failure — callers keep
        their heuristic estimate."""
        if self.mode != "local":
            return None
        try:
            return await self.engine.count_tokens(text)
        except Exception:
            return None

    async def count_prompt_tokens(self, messages: list, *, tools: list = None,
                                  image_b64=None,
                                  reasoning_budget: int = None) -> int | None:
        """Exact local count for the same rendered chat request as inference.

        The local adapter owns message projection and native-tool schema
        serialization. Reusing it here prevents the transcript economy from
        budgeting a flattened approximation while llama.cpp actually receives
        a much larger templated request. Multimodal observations use the same
        OpenAI content blocks as generation. The engine prefers llama.cpp's
        native chat input-token endpoint for its media accounting; the legacy
        template/tokenize fallback is only a compatibility approximation and
        can differ in either direction for image-bearing prompts.
        """
        if self.mode != "local":
            return None
        try:
            rendered_messages = _render_local_messages(messages, image_b64)
            template_payload = _build_local_template_payload(
                self, rendered_messages, reasoning_budget, tools)
            return await self.engine.count_prompt_tokens(template_payload)
        except Exception:
            return None

    async def stream(self, messages: list, sampling: dict = None, json_mode: bool = False,
                     image_b64=None, reasoning_budget: int = None, reasoning_sink=None,
                     route: str | None = None, tools: list = None, tool_call_sink=None,
                     stream_diagnostics: StreamDiagnostics | None = None,
                     internal_projection: bool = False, prompt_cache_key: str | None = None,
                     recovery_profile: str | None = None, allow_recovery: bool = True):
        from llm_recovery import stream_with_recovery
        stream_diagnostics = stream_diagnostics or StreamDiagnostics()
        options = dict(sampling=sampling, json_mode=json_mode, image_b64=image_b64,
            reasoning_budget=reasoning_budget, reasoning_sink=reasoning_sink, route=route,
            tools=tools, tool_call_sink=tool_call_sink, stream_diagnostics=stream_diagnostics,
            internal_projection=internal_projection, prompt_cache_key=prompt_cache_key)
        async with aclosing(stream_with_recovery(self, messages, options,
                recovery_profile=recovery_profile, allow_recovery=allow_recovery)) as owned_stream:
            async for token in owned_stream:
                yield token

    async def _stream_selected(self, messages: list, sampling: dict = None, json_mode: bool = False,
                     image_b64=None, reasoning_budget: int = None, reasoning_sink=None,
                     route: str | None = None, tools: list = None, tool_call_sink=None,
                     stream_diagnostics: StreamDiagnostics | None = None,
                     internal_projection: bool = False,
                     prompt_cache_key: str | None = None):
        """Yield reply tokens for the given chat messages.

        ``image_b64`` is the retained adapter name for one image or a list of
        typed transient observations. They are attached to the current user
        turn so multimodal local/cloud models see them directly.

        ``reasoning_budget`` can override the local runtime policy per request;
        pass ``0`` for an explicitly lightweight internal projection.

        ``route`` may pin a user-selected session route. A local request never
        changes to cloud, and a cloud request never changes to local, regardless
        of when an error occurs.

        `reasoning_sink`, if given, is called with each `reasoning_content` chunk a
        local thinking model emits. When a sink is provided the router never folds
        reasoning into the visible reply (so it can be shown separately, e.g. in the
        Activity Monitor); without one, legacy behaviour is preserved.

        ``tools`` is an optional list of provider function schemas
        calling. Streamed tool-call deltas go to ``tool_call_sink`` (a
        ``ToolCallAccumulator``). When tools are set, json_mode is ignored for
        the request body (providers reject tools + json_object together).
        """
        sampling = {**self.sampling, **(sampling or {})}
        prompt_cache_identity = resolve_prompt_cache_identity(prompt_cache_key)
        selected_mode = route if route in {"local", "cloud"} else self.mode
        provider = self.cloud_provider if selected_mode == "cloud" else "local"
        model_name = self.active_model_name(selected_mode) or "unselected"
        if selected_mode == "local":
            adapter = str(
                getattr(self.engine, "request_adapter", "")
                or f"{self.inference_runtime_id}.openai_chat_completions"
            )
            self.validate_model_request(
                provider="local",
                model=model_name,
                adapter=adapter,
                tools=tools,
                internal_projection=internal_projection,
            )
        try:
            from model_runtime.message_graph import build_message_graph
            vision_count = len(build_message_graph(messages, image_b64).images)
        except Exception:
            vision_count = (
                len(image_b64)
                if isinstance(image_b64, (list, tuple))
                else (1 if image_b64 else 0)
            )
        print(
            f"[model] dispatch route={selected_mode} "
            f"provider={provider} "
            f"model={model_name} "
            f"vision={'yes' if vision_count else 'no'} images={vision_count} "
            f"json={'yes' if json_mode and not tools else 'no'} "
            f"tools={len(tools) if tools else 0}",
            flush=True,
        )
        t0 = time.perf_counter()
        chunks = 0
        status = "ok"
        detail = ""
        stream_diagnostics = stream_diagnostics or StreamDiagnostics()
        diagnostic_tool_sink = counting_tool_sink(
            tool_call_sink, stream_diagnostics)
        model_call_token = begin_model_call(
            requested_route=route, selected_mode=selected_mode)
        try:
            if selected_mode == "local":
                stream_diagnostics.note_model("local", model_name)
                async with aclosing(self._call_local(
                        messages, sampling, json_mode, image_b64, reasoning_budget,
                        reasoning_sink=reasoning_sink, tools=tools,
                        tool_call_sink=diagnostic_tool_sink,
                        stream_diagnostics=stream_diagnostics,
                        prompt_cache_identity=prompt_cache_identity)) as owned_stream:
                    async for tok in owned_stream:
                        chunks += 1
                        yield tok
                return
            elif selected_mode == "cloud":
                async with aclosing(self._call_cloud(
                        messages, sampling, json_mode, image_b64, reasoning_budget,
                        reasoning_sink=reasoning_sink, tools=tools,
                        tool_call_sink=diagnostic_tool_sink,
                        stream_diagnostics=stream_diagnostics,
                        internal_projection=internal_projection,
                        prompt_cache_identity=prompt_cache_identity)) as owned_stream:
                    async for tok in owned_stream:
                        chunks += 1
                        yield tok
                return
            else:
                raise LocalEngineError(f"unknown mode: {selected_mode}")
        except asyncio.CancelledError:
            status = "cancelled"
            raise
        except GeneratorExit:
            status = "closed"
            raise
        except Exception as exc:
            code = getattr(exc, "status_code", None) or getattr(exc, "status", None)
            try:
                code_i = int(code) if code is not None else 0
            except (TypeError, ValueError):
                code_i = 0
            if code_i:
                status = f"http_{code_i}"
            elif "timeout" in str(exc).lower():
                status = "timeout"
            else:
                status = "error"
            detail = str(exc).replace("\n", " ")[:160]
            raise
        finally:
            ms = int(max(0.0, time.perf_counter() - t0) * 1000)
            extra = f" detail={detail}" if detail else ""
            actual_provider = stream_diagnostics.provider or provider
            actual_model = stream_diagnostics.model or model_name
            print(
                f"[model] done route={selected_mode} provider={actual_provider} "
                f"model={actual_model} ms={ms} chunks={chunks} "
                f"tool_deltas={stream_diagnostics.tool_deltas} "
                f"finish={log_finish_reason(stream_diagnostics)} "
                f"status={status}{extra}",
                flush=True,
            )
            end_model_call(model_call_token, outcome='succeeded' if status == 'ok' else 'cancelled' if status == 'cancelled' else 'unknown' if status == 'closed' else 'failed')
            bus = getattr(self, '_manifest_bus', None)
            if bus is not None:
                flushing = asyncio.create_task(bus.flush_ledger())
                try:
                    await asyncio.shield(flushing)
                except asyncio.CancelledError:
                    await flushing
                    raise

    def set_local_gate(self, factory) -> None:
        """Wrap local generation in a scheduler slot. ``factory()`` returns an
        async context manager acquired around each local call (track 3). The
        cloud path never contends for the single local engine, so it's ungated."""
        self._local_gate = factory

    async def _call_local(self, messages: list, sampling: dict, json_mode: bool = False,
                          image_b64: str = None, reasoning_budget: int = None,
                          reasoning_sink=None, tools: list = None, tool_call_sink=None,
                          stream_diagnostics=None, prompt_cache_identity=None):
        async with aclosing(_local_call_local(
                self, messages, sampling, json_mode, image_b64, reasoning_budget,
                reasoning_sink=reasoning_sink, tools=tools, tool_call_sink=tool_call_sink,
                stream_diagnostics=stream_diagnostics,
                prompt_cache_identity=prompt_cache_identity)) as owned_stream:
            async for tok in owned_stream:
                yield tok
    async def _call_cloud(self, messages: list, sampling: dict, json_mode: bool = False,
                          image_b64: str = None, reasoning_budget: int = None,
                          reasoning_sink=None, tools: list = None, tool_call_sink=None,
                          stream_diagnostics=None, internal_projection: bool = False,
                          prompt_cache_identity=None):
        async with aclosing(_cloud_call_cloud(
                self, messages, sampling, json_mode, image_b64, reasoning_budget,
                reasoning_sink=reasoning_sink, tools=tools, tool_call_sink=tool_call_sink,
                stream_diagnostics=stream_diagnostics,
                internal_projection=internal_projection,
                prompt_cache_identity=prompt_cache_identity)) as owned_stream:
            async for tok in owned_stream:
                yield tok
