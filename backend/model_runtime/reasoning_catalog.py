"""Model-specific reasoning contracts. Only local code chooses request fields.

OpenCode Console exposes models.dev v2 capabilities.reasoning. The small
offline table covers existing connections, key-only routes and cold starts.
Refresh against https://models.dev/experimental/v2.0/providers/opencode-go.json
and the corresponding provider documents. Catalog reviewed 2026-12-13.
"""

from __future__ import annotations

from typing import Any


_LEVELS = ("none", "minimal", "low", "medium", "high", "xhigh", "max")
_STANDARD = ("low", "medium", "high")
_EXTENDED = (*_STANDARD, "xhigh", "max")
_LOW_HIGH_MAX = ("low", "high", "max")
_CONSOLE = {"opencode-go", "opencode-zen"}


def catalog_reasoning(raw: Any) -> dict | None:
    """Keep only known controls. An explicit negative overrides offline data."""
    if not isinstance(raw, dict) or not isinstance(raw.get("supported"), bool):
        return None
    result = {"supported": raw["supported"]}
    if not raw["supported"]:
        return result
    offered = raw.get("effort")
    if isinstance(offered, list):
        result["effort"] = [level for level in _LEVELS if level in offered]
    if raw.get("toggle") is True:
        result["toggle"] = True
    default = raw.get("default")
    if isinstance(default, dict):
        value = default.get("value")
        if default.get("type") == "effort" and value in result.get("effort", ()):
            result["default"] = {"type": "effort", "value": value}
        elif result.get("toggle") and isinstance(value, bool):
            result["default"] = {"type": "toggle", "value": value}
    return result


def openrouter_rules(rows: list[dict]) -> dict[str, dict]:
    """OpenRouter distinguishes all gateway levels (null) from no selector (absent)."""
    result = {}
    for row in rows if isinstance(rows, list) else ():
        if not isinstance(row, dict) or not isinstance(row.get("id"), str) or not row["id"]:
            continue
        raw = row.get("reasoning")
        params = row.get("supported_parameters")
        supported = isinstance(raw, dict) or (isinstance(params, list) and "reasoning" in params)
        raw = raw if isinstance(raw, dict) else {}
        advertised = raw.get("supported_efforts", [])
        levels = _LEVELS if advertised is None else tuple(
            value for value in _LEVELS if isinstance(advertised, list) and value in advertised
        )
        mandatory = raw.get("mandatory")
        if mandatory is True:
            levels = tuple(level for level in levels if level != "none")
        rule = {"supported": supported, "efforts": levels, "default_effort": "",
                "effort_field": "reasoning.effort" if levels else ""}
        if isinstance(mandatory, bool):
            rule["mandatory"] = mandatory
        if isinstance(raw.get("default_enabled"), bool):
            rule["default_enabled"] = raw["default_enabled"]
        if mandatory is False:
            if not levels:
                rule.update(toggle=True, minimum_fields={"reasoning.enabled": False})
            elif "none" not in levels:
                rule.update(efforts=("off", *levels), off_field="reasoning.enabled")
        default = raw.get("default_effort")
        if mandatory is not True and (raw.get("default_enabled") is False or default == "none"):
            rule["default_effort"] = next((v for v in ("off", "none") if v in rule["efforts"]), "")
        elif default in levels:
            rule["default_effort"] = default
        result[row["id"]] = rule
    return result


def _models(ids: str, levels: tuple[str, ...] = (), *, default: str | bool = "", toggle: bool = False):
    return dict.fromkeys(ids.split(), (levels, default, toggle))


# Match exact provider IDs. Two subscriptions can serve the same model with
# different capabilities, notably Kimi K3 and DeepSeek V4 on Go versus Zen.
_COMMON = {
    **_models("kimi-k3.1-pro", _LOW_HIGH_MAX, default="max"),
    **_models("claude-haiku-5-5", _EXTENDED, toggle=True),
    **_models("glm-5.2", ("high", "max")),
    **_models("glm-5.3 glm-5.3-flash", _LOW_HIGH_MAX),
    **_models("gpt-5.6-luna gpt-6-luna", ("none", *_EXTENDED)),
    **_models("grok-4.7", (*_STANDARD, "xhigh")),
    **_models("gemini-4-argon step-5-preview-free", _STANDARD),
    **_models("minimax-m3.1-flash-free beam-free cat-jam-free", _EXTENDED),
    **_models("muse-ember-1.1-free crouton-alpha-free", ("minimal", *_EXTENDED)),
    **_models("subq-savant-1.4-free", _LOW_HIGH_MAX, default="high"),
    **_models("qwen3.8-flash qwen3.8-max", ("low", "medium", "xhigh"), toggle=True),
    **_models("longcat-2.5-free longcat-2.5-preview-free minimax-m3", toggle=True),
    **_models("minimax-m2.7"),
}
_GPT = {
    **_models("gpt-5.1", ("none", *_STANDARD)),
    **_models("gpt-5.2 gpt-5.4 gpt-5.4-mini gpt-5.4-nano gpt-5.5", ("none", *_STANDARD, "xhigh")),
    **_models("gpt-5.4-pro gpt-5.5-pro", ("medium", "high", "xhigh")),
    **_models("gpt-5.6-luna gpt-5.6-sol gpt-5.6-terra gpt-6-luna gpt-6-sol", ("none", *_EXTENDED)),
    **_models("gpt-6-astra gpt-6.1-sol gpt-6.2-astra gpt-6.2-sol gpt-6.3-astra", _EXTENDED),
}
_KIMI = {
    **_models("kimi-k3 kimi-k3.1-pro kimi-k3.1-pro-highspeed", _LOW_HIGH_MAX, default="max"),
    **_models("kimi-k2.6", default=True, toggle=True),
    **_models("kimi-k2.7-code kimi-k2.7-code-highspeed"),
}
_OFFLINE = {
    "opencode-go": {
        **_COMMON,
        **_models("kimi-k3", ("max",)),
        **_models("deepseek-v4-pro", ("high", "max")),
        **_models("deepseek-v4.1-flash glm-5.4", _LOW_HIGH_MAX),
        **_models("beam-contributor space-bunny minimax-m3.1-flash step-5", _EXTENDED),
        **_models("minimax-m4", _EXTENDED, default="max"),
        **_models("gemini-4-argon-contributor step-5-preview", _STANDARD),
        **_models("hy3", ("none", "low", "high")),
        **_models("hy4 hy4-preview hy4-flash", ("none", "high")),
        **_models("muse-spark-1.2-contributor muse-spark-1.3-contributor", ("minimal", *_STANDARD, "xhigh")),
        **_models("qwen4-max", ("low", "high", "xhigh"), toggle=True),
        **_models("qwen3.7-plus longcat-2.0 longcat-2.5", toggle=True),
        **_models("iceman-contributor-free hungerg-free mimo-v2.5 mimo-v2.5-pro mimo-v2.6-flash mimo-v2.6-pro"),
    },
    "opencode-zen": {
        **_COMMON, **_GPT,
        **_models("deepseek-v4-pro", ("high", "max"), toggle=True),
        **_models("deepseek-v4-flash deepseek-v4-flash-vision-exp deepseek-v4.1-flash "
                  "deepseek-v4.1-flash-free kimi-k3", _LOW_HIGH_MAX, toggle=True),
        **_models("deepseek-v4-flash-free glm-5.3-flash-free", _LOW_HIGH_MAX),
        **_models("claude-opus-4-5 gemini-3.1-pro gemini-3.7-flash gemini-3.8-flash gemini-4-carbon", _STANDARD),
        **_models("claude-opus-4-6 claude-sonnet-4-6", (*_STANDARD, "max")),
        **_models("claude-opus-4-7 claude-opus-4-8 claude-opus-5 claude-sonnet-5 claude-sonnet-5-5 "
                  "claude-opus-5-5 claude-fable-5 claude-fable-5-1 claude-fable-5-2", _EXTENDED),
        **_models("gemini-3-flash gemini-3.5-flash gemini-3.5-flash-lite gemini-3.6-flash", ("minimal", *_STANDARD)),
        **_models("gemini-4-hydrogen gemini-4-neon", (*_STANDARD, "xhigh"), default="high"),
        **_models("qwen4-max-free", ("low", "high", "xhigh"), toggle=True),
        **_models("glm-4.6 glm-4.7 glm-5 glm-5.1 kimi-k2.5 kimi-k2.5-free kimi-k2.6", toggle=True),
        **_models("iceman-free big-pickle kimi-k2-thinking"),
    },
    "openai": {**_GPT, **_models("o1 o3 o3-mini o4-mini", _STANDARD)},
    "kimi-coding": _KIMI,
    "kimi-coding-cn": _KIMI,
    "deepseek": _models("deepseek-flash deepseek-v4-pro deepseek-v4-flash deepseek-v4-flash-vision-exp",
                        _LOW_HIGH_MAX, default="high", toggle=True),
    "zai": {
        **_models("glm-4.5 glm-4.6 glm-4.7 glm-5 glm-5.1", default=True, toggle=True),
        **_models("glm-5.2", ("high", "max"), default="max", toggle=True),
        **_models("glm-5.3 glm-5.3-flash glm-5.4", _LOW_HIGH_MAX, default="max"),
    },
    "anthropic": {
        # Opus 4.5 uses budgeted thinking rather than the adaptive switch.
        **_models("claude-opus-4-5 claude-opus-4-5-20251101", _STANDARD),
        **_models("claude-sonnet-4-6 claude-opus-4-6", (*_STANDARD, "max"), toggle=True),
        **_models("claude-opus-4-7 claude-opus-4-8 claude-opus-5 claude-sonnet-5", _EXTENDED, toggle=True),
        **_models("claude-fable-5 claude-fable-5-1", _EXTENDED),
        **_models("claude-fable-5-2 claude-sonnet-5-5", _EXTENDED, default="high"),
        **_models("claude-haiku-5-5", _EXTENDED, default="medium", toggle=True),
        **_models("claude-opus-5-5", _EXTENDED, default="medium"),
    },
    "gemini": {
        **_models("gemini-3-flash-preview", ("minimal", *_STANDARD), default="high"),
        **_models("gemini-3.1-flash-lite", ("minimal", *_STANDARD), default="minimal"),
        **_models("gemini-3.5-flash", ("minimal", *_STANDARD)),
        **_models("gemini-3-pro-preview", ("low", "high"), default="high"),
        **_models("gemini-3.5-flash-lite", ("minimal", *_STANDARD), default="minimal"),
        **_models("gemini-3.6-flash", ("minimal", *_STANDARD), default="medium"),
        **_models("gemini-3.1-pro-preview", _STANDARD, default="high"),
        **_models("gemini-3.1-pro-preview-customtools gemini-3.7-flash", _STANDARD),
        **_models("gemini-3.8-flash gemini-4-argon gemini-4-carbon", _STANDARD, default="medium"),
        **_models("gemini-4-hydrogen gemini-4-neon", (*_STANDARD, "xhigh"), default="high"),
        **_models("gemini-2.5-pro"),
    },
}


def reasoning_contract(profile, model: str, advertised=None) -> dict:
    """Translate exact model capabilities into the selected adapter's wire format."""
    name = profile.name
    metadata = catalog_reasoning(advertised) if name in _CONSOLE else None
    # The subscription transport wraps the same Gemini generationConfig.
    family = "gemini" if name == "google-antigravity" else name
    known = _OFFLINE.get(family, {}).get(model)
    if metadata is not None:
        if not metadata["supported"]:
            return {"supported": False, "efforts": (), "effort_field": ""}
        levels = tuple(metadata.get("effort", ()))
        toggle = bool(metadata.get("toggle"))
        default = (metadata.get("default") or {}).get("value", "")
    elif known is not None:
        levels, default, toggle = known
    else:
        return {}
    wire = profile.for_model(model)
    field = {"gemini": "generationConfig.thinkingConfig.thinkingLevel",
             "anthropic": "output_config.effort"}.get(wire.api_style, "reasoning_effort")
    if wire.wire_transport == "responses":
        field = "reasoning.effort"
    result = {"supported": True, "effort_field": field if levels else "", "efforts": levels,
              "default_effort": default if default in levels else ""}
    if toggle and wire.api_style != "gemini" and wire.wire_transport != "responses":
        result["thinking_type"] = "adaptive" if model.startswith("claude-") else "enabled"
        if levels:
            if "none" not in levels:
                result["efforts"] = ("off", *levels)
        else:
            result["toggle"] = True
            if isinstance(default, bool):
                result["default_enabled"] = default
    return result
