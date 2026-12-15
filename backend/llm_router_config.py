"""LLM config load/save and mode helpers for LLMRouter.

Pure-ish helpers that keep atomic persistence and default merge out of the
router class body. Methods on ``LLMRouter`` remain thin wrappers.
"""

from __future__ import annotations

from copy import deepcopy
import json
import os
from pathlib import Path
import tempfile

from file_lock import locked_file

DEFAULT_LLM_CONFIG: dict = {
    "mode": "local",
    "local": {},
    "inference": {"runtime": "llamacpp", "runtimes": {}},
    "sampling": {},
}


def provider_recovery_config(cfg: dict) -> dict:
    """Absent configuration enables no route switching or auxiliary routing."""
    from model_runtime.provider_recovery import normalize_recovery_config
    return normalize_recovery_config(cfg.get("provider_recovery"))

def load_llm_config(path: str, *, preserve_invalid: bool = True) -> dict:
    """Load configuration without silently overwriting malformed state.

    A missing file starts from defaults. A malformed existing file is moved to
    a collision-safe ``.corrupt`` sibling before defaults are returned, keeping
    encrypted credentials and user settings recoverable. If preservation fails,
    startup fails instead of allowing a later settings write to destroy evidence.
    """
    try:
        with open(path, "r", encoding="utf-8") as f:
            cfg = json.load(f)
        if not isinstance(cfg, dict):
            raise ValueError("LLM config must be an object")
        if cfg.get("mode") not in {"local", "cloud"}:
            cfg["mode"] = "local"
        cfg.pop("fallback", None)
        cfg.pop("subagent_enabled", None)
        cfg.pop("vision", None)
        cfg.pop("events", None)
        local = cfg.get("local")
        if isinstance(local, dict):
            local.pop("reasoning", None)
        cloud = cfg.get("cloud")
        if isinstance(cloud, dict):
            cloud.pop("xai_reasoning_effort", None)
            cloud.pop("openai-codex_reasoning_effort", None)
            for provider in ("xai", "openai-codex"):
                block = cloud.get(provider)
                if isinstance(block, dict):
                    block.pop("reasoning_effort", None)
        voice = cfg.get("voice")
        if isinstance(voice, dict):
            voice.setdefault("stt_provider", "xai" if voice.get("stt_route") == "cloud" else "local")
            voice.setdefault("tts_provider", "xai" if voice.get("tts_route") == "cloud" else "kokoro")
            voice.setdefault("auto_tts", bool(voice.get("tts_enabled", False)))
            voice.setdefault("stt", {})
            voice.setdefault("tts", {})
            for key in ("stt_route", "tts_route", "tts_enabled", "muted",
                        "cloud_voice", "cloud_language"):
                voice.pop(key, None)
        return cfg
    except FileNotFoundError:
        if Path(path).name == "llm_config.json":
            defaults = Path(path).with_name("llm_config.default.json")
            if defaults.is_file():
                return load_llm_config(str(defaults), preserve_invalid=False)
        return deepcopy(DEFAULT_LLM_CONFIG)
    except OSError as exc:
        raise RuntimeError(f"LLM config could not be read: {exc}") from exc
    except ValueError as exc:
        if not preserve_invalid:
            raise
        candidate = path + ".corrupt"
        index = 1
        while os.path.exists(candidate):
            candidate = f"{path}.corrupt.{index}"
            index += 1
        try:
            os.replace(path, candidate)
        except Exception as preserve_exc:
            raise RuntimeError(
                f"LLM config is invalid and could not be preserved: {preserve_exc}"
            ) from exc
        print(
            f"[variant1-backend] invalid llm_config preserved at {candidate}; defaults",
            flush=True,
        )
        return deepcopy(DEFAULT_LLM_CONFIG)


def check_install_selection(path: str, baseline: dict, key: str) -> None:
    from model_runtime.install_binding import STALE, settings_key

    if baseline is None or settings_key(baseline) != key:
        raise RuntimeError(STALE)
    with locked_file(str(path) + ".lock"):
        if settings_key(load_llm_config(path, preserve_invalid=False)) != key:
            raise RuntimeError(STALE)


def _check_runtime_edits(before: dict, after: dict, current: dict, explicit: dict | None) -> None:
    original = before.get("inference", {})
    proposed = after.get("inference", {})
    reviewed = (explicit or {}).get("inference", {})
    if original == proposed and not reviewed:
        return
    saved = current.get("inference", {})
    for section in (original, proposed, reviewed, saved):
        if not isinstance(section, dict) or not isinstance(section.get("runtimes", {}), dict):
            raise RuntimeError("Invalid inference settings. Reload before editing.")
    previous = original.get("runtimes", {})
    updated = proposed.get("runtimes", {})
    on_disk = saved.get("runtimes", {})
    touched = set(reviewed.get("runtimes", {}))
    touched.update(key for key in previous.keys() | updated.keys() if previous.get(key) != updated.get(key))
    conflict = "Saved inference settings changed. Reload before editing."
    if "runtime" in reviewed or original.get("runtime") != proposed.get("runtime"):
        if saved.get("runtime", "llamacpp") != original.get("runtime", "llamacpp"):
            raise RuntimeError(conflict)
        touched.add(reviewed.get("runtime") or proposed.get("runtime") or "llamacpp")
    if any(on_disk.get(key) != previous.get(key) for key in touched):
        raise RuntimeError(conflict)


def check_runtime_selection(config_path: str | None, baseline: dict | None, runtime_id: str) -> None:
    if not config_path or baseline is None:
        return
    with locked_file(str(config_path) + ".lock"):
        current = load_llm_config(config_path, preserve_invalid=False)
        _check_runtime_edits(baseline, baseline, current, {"inference": {"runtime": runtime_id}})


def _merge_config_changes(before: dict, after: dict, current: dict) -> None:
    for key in before.keys() - after.keys():
        current.pop(key, None)
    for key, value in after.items():
        if key in before and before[key] == value:
            continue
        previous = before.get(key, {})
        if all(isinstance(item, dict) for item in (previous, value, current.get(key))):
            _merge_config_changes(previous, value, current[key])
        else:
            current[key] = deepcopy(value)


def save_config(
    config_path: str | None,
    cfg: dict,
    *,
    strict: bool = False,
    baseline: dict | None = None,
    explicit: dict | None = None,
) -> bool:
    """Atomically write cfg to ``config_path``.

    Ordinary preference changes remain best-effort for compatibility. Lifecycle
    transactions pass ``strict=True`` so a candidate model is never reported as
    committed when the durable configuration could not be replaced.
    """
    if not config_path:
        if strict:
            raise RuntimeError("LLM config path is not configured")
        return False
    try:
        target = Path(config_path)
        target.parent.mkdir(parents=True, exist_ok=True)
        with locked_file(str(target) + ".lock"):
            snapshot = deepcopy(cfg)
            value = snapshot
            existing = baseline is not None and target.is_file()
            if baseline is not None and (existing or snapshot.get("inference") or explicit):
                current = load_llm_config(config_path, preserve_invalid=False)
                if explicit and "runtime_tag" in explicit.get("local", {}):
                    from model_runtime.install_binding import STALE, settings_key

                    if settings_key(current) != settings_key(baseline):
                        raise RuntimeError(STALE)
                _check_runtime_edits(baseline, snapshot, current, explicit if existing else snapshot)
                if explicit and "cloud" in explicit:
                    from model_runtime.recovery_authority import LEGACY_FIELD, verify_legacy_write

                    if LEGACY_FIELD in explicit["cloud"] and (existing or (baseline.get("cloud") or {}).get(LEGACY_FIELD)):
                        verify_legacy_write(baseline, current, explicit["cloud"])
                if explicit and "provider_recovery" in explicit:
                    from model_runtime.recovery_authority import verify_write
                    verify_write(baseline, current, explicit["provider_recovery"])
                if existing:
                    value = current
                    _merge_config_changes(baseline, snapshot, value)
                    if explicit:
                        _merge_config_changes({}, explicit, value)
                        if "provider_recovery" in explicit:
                            value["provider_recovery"] = snapshot["provider_recovery"]
            temporary = None
            try:
                with tempfile.NamedTemporaryFile(
                    mode="w", dir=target.parent, prefix=target.name + ".", suffix=".tmp",
                    encoding="utf-8", delete=False,
                ) as handle:
                    temporary = Path(handle.name)
                    json.dump(value, handle, indent=2)
                    handle.flush()
                    os.fsync(handle.fileno())
                os.replace(temporary, target)
            finally:
                if temporary is not None:
                    temporary.unlink(missing_ok=True)
            if baseline is not None:
                baseline.clear()
                baseline.update(snapshot)
        return True
    except Exception as e:
        if strict:
            raise
        print(f"[router] save_config failed: {e}", flush=True)
        return False


def apply_mode(cfg: dict, mode: str) -> bool:
    """Set the user-selected main-model mode. Returns True if applied."""
    if mode not in ("local", "cloud"):
        return False
    cfg["mode"] = mode
    return True


def apply_local_model(cfg: dict, model_path: str, mmproj_path: str = "") -> None:
    """Update local model and projector paths."""
    loc = cfg.setdefault("local", {})
    loc["model"] = model_path
    loc["mmproj"] = mmproj_path or ""
