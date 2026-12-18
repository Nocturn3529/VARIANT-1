from __future__ import annotations

from collections.abc import Mapping
import os
import re


_PATH_VARIABLE = re.compile(
    r"'[^']*(?:'|$)|%%|\$\$|%([^%]*)%|\$\{([^}]*)\}|\$([A-Za-z_0-9-]+)"
    if os.name == "nt" else r"\$(?:\{([^}]*)\}|(\w+))"
)


def is_host_setting(name: str) -> bool:
    key = name.upper()
    return key == "VARIANT1_SECRETSTORE_KEY" or key.startswith("VARIANT1_RUST_")


def filter_environment(values: Mapping[str, str]) -> dict[str, str]:
    return {name: values[name] for name in values if not is_host_setting(os.fsdecode(name))}


def expand_user_path(value: str) -> str:
    value = os.path.expanduser(value)
    if "VARIANT1_" not in value.upper():
        return os.path.expandvars(value)

    def expand(match: re.Match[str]) -> str:
        if match.lastindex is None:
            return match[0][0] if match[0] in ("%%", "$$") else match[0]
        key = match[match.lastindex]
        if is_host_setting(key):
            return match[0]
        return os.environ.get(key, match[0])

    return _PATH_VARIABLE.sub(expand, value)
