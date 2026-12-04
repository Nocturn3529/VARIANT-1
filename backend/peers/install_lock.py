from file_lock import acquire as _acquire, release


def acquire(path, timeout=30, cancelled=None):
    try:
        return _acquire(path, timeout, cancelled)
    except InterruptedError as exc:
        raise InterruptedError("Grok adapter setup was cancelled") from exc
    except TimeoutError as exc:
        raise TimeoutError("Another Grok adapter setup is still running") from exc
