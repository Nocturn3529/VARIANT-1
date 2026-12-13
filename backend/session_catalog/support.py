"""Fail-closed provider/model qualification for the pinned Python surface.

The disclosure profile belongs to the durable chat.  A model route may be
rejected, but it may never cause the chat to receive a different tool topology.
"""

from __future__ import annotations

from dataclasses import dataclass
import fnmatch
from typing import Any, Iterable

from .profiles import (
    ACTION_SURFACE,
    IPYTHON_SCHEMA_REVISION,
    canonical_action_surface,
    is_action_surface,
)

QUALIFIED_STATUSES = frozenset({"qualified", "canary", "developer"})


class UnsupportedModelRoute(RuntimeError):
    """Raised before provider I/O when a pinned surface is not qualified."""

    def __init__(
        self,
        *,
        profile: str,
        provider: str,
        model: str,
        adapter: str,
        reason: str,
    ) -> None:
        self.profile = str(profile or "")
        self.provider = str(provider or "")
        self.model = str(model or "")
        self.adapter = str(adapter or "")
        self.reason = str(reason or "unsupported")
        super().__init__(
            "model route is not qualified for the chat's pinned action surface "
            f"({self.profile}; {self.provider}/{self.model}; {self.adapter}): "
            f"{self.reason}. Choose a qualified model, create/migrate a chat "
            "explicitly, or cancel."
        )


def _norm(value: Any) -> str:
    return str(value or "").strip().lower().replace("\\", "/")


def _matches(pattern: str, value: str) -> bool:
    clean = _norm(pattern) or "*"
    return fnmatch.fnmatchcase(_norm(value), clean)


@dataclass(frozen=True)
class SupportRule:
    profile: str
    provider: str
    model: str
    adapter: str
    status: str
    evidence: str = ""

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> "SupportRule":
        return cls(
            profile=str(raw.get("profile") or "").strip(),
            provider=str(raw.get("provider") or "*").strip(),
            model=str(raw.get("model") or "*").strip(),
            adapter=str(raw.get("adapter") or "*").strip(),
            status=str(raw.get("status") or "unqualified").strip().lower(),
            evidence=str(raw.get("evidence") or "").strip(),
        )

    def matches(self, profile: str, provider: str, model: str, adapter: str) -> bool:
        return (
            _matches(self.profile, profile)
            and _matches(self.provider, provider)
            and _matches(self.model, model)
            and _matches(self.adapter, adapter)
        )


class SupportMatrix:
    """Immutable request-time view of configured route qualification."""

    def __init__(self, rules: Iterable[SupportRule] = ()) -> None:
        self.rules = tuple(rules)

    @classmethod
    def from_config(cls, cfg: dict[str, Any] | None, *, native_api_keys: Iterable[str] = (),
                    go_profile=None) -> "SupportMatrix":
        block = dict(
            ((cfg or {}).get("action_surface") or (cfg or {}).get("astb") or {})
        )
        rows = block.get("support_matrix") or ()
        rules = []
        for row in rows:
            if not isinstance(row, dict) or not str(row.get("profile") or "").strip():
                continue
            normalized = dict(row)
            normalized["profile"] = canonical_action_surface(normalized.get("profile"))
            rules.append(SupportRule.from_dict(normalized))
        existing = cls(rules)
        legacy_nous = {"upstage/solar-pro4:free", "meituan/longcat-2.5-preview:free"}
        configured_nous = {rule.model for rule in rules
                           if rule.provider == "hermes" and rule.model in legacy_nous}
        legacy_qualifications = [existing.qualification(profile=ACTION_SURFACE, provider="hermes",
                                  model=model, adapter="openai.chat_completions") for model in configured_nous]
        if any(rule.provider == "hermes" and rule.model == "upstage/solar-pro4:free"
               and rule.status in QUALIFIED_STATUSES for rule in rules) and not any(
                   rule.matches(ACTION_SURFACE, "hermes", "meituan/longcat-2.5-preview:free", "openai.chat_completions") for rule in rules):
            rules.append(SupportRule(ACTION_SURFACE, "hermes",
                "meituan/longcat-2.5-preview:free", "openai.*", "developer",
                "Explicit Nous proxy route with Python-tool protocol fixtures; model task benchmark qualification remains pending."))
        if any(rule and rule.status in QUALIFIED_STATUSES for rule in legacy_qualifications):
            november_smoke = "Native VARIANT-1 Python-tool smoke through the signed-in Nous proxy on 2026-11-21."
            for model, adapter, evidence in (
                ("meituan/longcat-2.5:free", "openai.*", november_smoke),
                ("qwen/qwen4-max:free", "openai.*", november_smoke),
                ("stepfun/step-3.7-flash:free", "openai.chat_completions",
                 "Step 3.7 Flash issued a native VARIANT-1 ipython call and read a test file through the signed-in Nous proxy on 2026-12-04."),
                ("upstage/solar-mini-4-5:free", "openai.chat_completions",
                 "Solar Mini 4.5 issued three native VARIANT-1 ipython calls to read, edit and read back a test file through the signed-in Nous proxy on 2026-12-04."),
            ):
                if not any(rule.matches(ACTION_SURFACE, "hermes", model, "openai.chat_completions")
                           for rule in rules):
                    rules.append(SupportRule(ACTION_SURFACE, "hermes", model, adapter, "developer", evidence))
        native_keys = frozenset(native_api_keys)
        for provider, models, adapter in (
            ("anthropic", "claude-*", "anthropic.messages"),
            ("gemini", "gemini-*", "gemini.generate_content"),
        ):
            if provider in native_keys:
                rules.append(SupportRule(ACTION_SURFACE, provider, models, adapter, "developer",
                    "Native API-key adapter verified with a local Python tool-call fixture."))
        oauth = (((cfg or {}).get('cloud') or {}).get('oauth') or {})
        go = oauth.get("opencode-go") or {}
        if go.get("console_profile") and isinstance(go.get("console_models"), dict):
            for model, wire in go["console_models"].items():
                if wire in {"openai", "anthropic", "gemini"} and model and not any(c in model for c in "*?[]"):
                    # The workspace grants the exact ID. Its adapter can change
                    # between releases while the saved catalog stays the same.
                    if go_profile is not None:
                        wire = go_profile.for_model(model).api_style
                    rules.append(SupportRule(ACTION_SURFACE, "opencode-go", model, f"{wire}.*", "developer",
                        "The signed-in Go workspace advertises this coding model. Its VARIANT-1 adapter has local tool-call coverage."))
        for provider, models, adapter in (
            ('google-antigravity', 'gemini-*', 'gemini.*'),
            ('minimax-oauth', '*', 'anthropic.*'),
            ('minimax-oauth-cn', '*', 'anthropic.*'),
        ):
            record = oauth.get(provider) or {}
            if record.get('access_token') or record.get('refresh_token'):
                rules.append(SupportRule(ACTION_SURFACE, provider, models, adapter, 'developer',
                    'Connected native OAuth adapter; Python function-call, cancellation, refresh and wire fixtures verified. Model task quality is not benchmark-qualified.'))
        return cls(rules)

    def qualification(
        self,
        *,
        profile: str,
        provider: str,
        model: str,
        adapter: str,
    ) -> SupportRule | None:
        matches = [
            rule for rule in self.rules
            if rule.matches(profile, provider, model, adapter)
        ]
        if not matches:
            return None
        denied = [rule for rule in matches if rule.status not in QUALIFIED_STATUSES]
        return denied[0] if denied else matches[0]

    def validate(
        self,
        *,
        profile: str,
        provider: str,
        model: str,
        adapter: str,
    ) -> SupportRule:
        clean_profile = canonical_action_surface(profile or ACTION_SURFACE)
        if not is_action_surface(clean_profile):
            raise UnsupportedModelRoute(
                profile=clean_profile,
                provider=provider,
                model=model,
                adapter=adapter,
                reason="unknown action-surface profile",
            )
        rule = self.qualification(
            profile=clean_profile,
            provider=provider,
            model=model,
            adapter=adapter,
        )
        if rule is None:
            raise UnsupportedModelRoute(
                profile=clean_profile,
                provider=provider,
                model=model,
                adapter=adapter,
                reason="no support-matrix qualification exists",
            )
        if rule.status not in QUALIFIED_STATUSES:
            raise UnsupportedModelRoute(
                profile=clean_profile,
                provider=provider,
                model=model,
                adapter=adapter,
                reason=f"route status is {rule.status}",
            )
        return rule

    def public_snapshot(self) -> dict[str, Any]:
        return {
            "schema": "variant1.astb.support-matrix.v1",
            "rules": [
                {
                    "profile": row.profile,
                    "provider": row.provider,
                    "model": row.model,
                    "adapter": row.adapter,
                    "status": row.status,
                    "evidence": row.evidence,
                }
                for row in self.rules
            ],
        }


def current_action_surface() -> tuple[str, str]:
    """Return the active request's effective support profile and schema.

    Mutation authority is a mutable session capability and never changes the
    provider surface or support qualification profile.
    """

    try:
        from run_context import current_run_context

        ctx = current_run_context()
    except Exception:
        ctx = None
    config = getattr(ctx, "run_config", None) if ctx is not None else None
    profile = canonical_action_surface(
        getattr(config, "action_surface", "") or ACTION_SURFACE
    )
    schema = str(
        getattr(config, "provider_tool_schema_revision", "")
        or IPYTHON_SCHEMA_REVISION
    )
    return profile, schema


def validate_tool_projection(profile: str, schema_revision: str, tools: list | None) -> None:
    names = [
        str(item.get("name") or "")
        for item in (tools or ())
        if isinstance(item, dict)
    ]
    if not is_action_surface(profile):
        raise UnsupportedModelRoute(
            profile=profile,
            provider="projection",
            model="projection",
            adapter=schema_revision,
            reason="unsupported action surface",
        )
    if schema_revision != IPYTHON_SCHEMA_REVISION:
        raise UnsupportedModelRoute(
            profile=profile,
            provider="projection",
            model="projection",
            adapter=schema_revision,
            reason="provider schema revision does not match persistent Python",
        )
    if names != ["ipython"]:
        raise UnsupportedModelRoute(
            profile=profile,
            provider="projection",
            model="projection",
            adapter=schema_revision,
            reason="requests must expose exactly one ipython schema",
        )
