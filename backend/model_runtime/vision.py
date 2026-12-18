"""Vision description for images captured by Desktop Fabric.

``describe()`` routes the image through the selected main-model path
(``llm_profiles.complete(profile="vision")``): local multimodal llama.cpp with
mmproj, or the selected cloud vision-capable model. This module deliberately
has no screen-capture path; Desktop Fabric is the sole capture authority.
"""

import base64

VISION_PROMPT = (
    "You are the eyes of a desktop assistant. Describe what is on this screen "
    "concisely, in EXACTLY this format, one line each:\n"
    "Active app: [foreground app name]\n"
    "File/document open: [filename and type if visible, else none]\n"
    "Visible content: [one short sentence on what is on screen]\n"
    "Errors visible: [any error messages/warnings/highlighted text, else none]\n"
    "Other context: [browser tabs, taskbar, anything else relevant, else none]"
)


class VisionUnavailable(RuntimeError):
    pass


def reviewed_vision_route(router) -> str:
    from model_runtime.recovery_authority import allowed

    current = getattr(router, "recovery_scope", None)
    scope = current() if callable(current) else None
    if scope is None or scope.router is not router or not scope.allow_recovery:
        return ""
    choices = scope.policy["auxiliary_routes"].get("vision") or []
    active = router.bound_model_route() or {}
    if (not choices or not active or not allowed(router, scope)
            or scope.effective_identity != router.recovery_wire_identity(active)):
        return ""
    for choice in choices:
        if (choice["mode"] == active.get("mode")
                and router._kn(choice["provider"]) == active.get("provider")
                and choice["model"] == active.get("model")):
            return ""
    return choices[0]["mode"]


def available_vision_routes(router, *, exclude: tuple[str, ...] = ()) -> tuple[str, ...]:
    """Return configured routes that can inspect pixels, active route first."""
    if exclude:
        reviewed = reviewed_vision_route(router)
        return (reviewed,) if reviewed and exclude == (router.mode,) else ()
    cfg = router.cfg
    vcfg = cfg.get("vision", {}) or {}
    local_cfg = cfg.get("local", {}) or {}
    engine = getattr(router, "engine", None)
    local_capable = bool(
        getattr(engine, "mmproj", "")
        or local_cfg.get("mmproj")
        or vcfg.get("local_capable", False)
    )
    cloud_capable = bool(router.cloud_route_ready(require_vision=True))
    active = router.mode if router.mode in {"local", "cloud"} else "local"
    ordered = (active, "cloud" if active == "local" else "local")
    return tuple(
        route
        for route in ordered
        if (route == "local" and local_capable) or (route == "cloud" and cloud_capable)
    )


async def describe(router, image_bytes: bytes, prompt: str = VISION_PROMPT,
                   timeout_s: float = 60.0, route: str = "auto") -> str:
    """Return a text description through the selected main-model route.

    The ordinary router owns provider adapters, OAuth refresh, credential pools,
    fallback, URL normalization, and multimodal request shapes. Keeping this on
    that path prevents vision from becoming a subtly different cloud client.
    """
    b64 = base64.b64encode(image_bytes).decode("ascii")
    requested_route = str(route or "auto").strip().lower()
    reviewed = reviewed_vision_route(router)
    if reviewed and requested_route in {reviewed, "auto"}:
        selected_route = "auto"
    elif requested_route in {"local", "cloud"}:
        routes = available_vision_routes(router)
        selected_route = requested_route if requested_route in routes else ""
    else:
        routes = available_vision_routes(router)
        selected_route = routes[0] if routes else ""
        if router.mode == "local" and selected_route != "local":
            selected_route = ""
    if not selected_route:
        raise VisionUnavailable(
            "No configured model route can inspect image pixels."
        )
    try:
        from llm_profiles import complete
        return await complete(
            router,
            [{"role": "system", "content": "You convert images into concise factual screen context."},
             {"role": "user", "content": prompt}],
            profile="vision",
            require_complete=True,
            max_tokens=400,
            image_b64=b64,
            route=selected_route,
        )
    except Exception as exc:
        raise VisionUnavailable(f"{selected_route} vision failed: {exc}") from exc
