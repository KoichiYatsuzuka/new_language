# native_try_py.py — speed_plan.md 2-23。gate/ffi/native_try.ar が読む


class Own(Exception):
    pass


def fail_value() -> int:
    raise ValueError("from python")


def fail_own() -> int:
    raise Own("own")
