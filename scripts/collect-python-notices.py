"""Write the Electron backend's dependency notices to its staging directory."""
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "backend"))
from worker_notices import (
    NoticeCollectionError, _cpython_license_path, _dependency_inventory, collect_notices, root,
)


def main() -> None:
    text = collect_notices()
    target = root / "backend/dist/Variant1Backend/_internal/THIRD_PARTY_LICENSES.txt"
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(text, encoding="utf-8")
    inv = _dependency_inventory()
    print(
        "Collected Python dependency and CPython notices "
        f"from {inv.relative_to(root).as_posix()} "
        f"({_cpython_license_path().name})."
    )


if __name__ == "__main__":
    try:
        main()
    except NoticeCollectionError as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        raise SystemExit(1) from exc
