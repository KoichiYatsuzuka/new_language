# py_tuple_floats.ar が読む Python のモジュール
def table() -> dict[str, float]:
    return {"a": 1.5, "b": 2}


def pair() -> tuple[str, float]:
    return ("p", 3)


def nested() -> tuple[int, tuple[float, float]]:
    return (1, (2, 2.5))


def pairs() -> list[tuple[str, float]]:
    return [("x", 1), ("y", 0.5)]


def bad() -> tuple[str, float]:
    return ("p", "q")


def big() -> tuple[str, int]:
    return ("p", 2 ** 70)


def frozen() -> frozenset[float]:
    return frozenset([1])


def maybe() -> list[tuple[str, float | None]]:
    return [("x", 1), ("y", None)]


def keyed() -> dict[tuple[int, float], str]:
    return {(1, 2): "k"}
