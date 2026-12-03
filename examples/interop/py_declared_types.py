# py_declared_types.py — py_declared_types.ar / py_declared_types_error.ar が CPython で使うモジュール（open_bugs.md の #21）
from typing import Any, Callable, Iterator

count: int = 3
huge: int = 10 ** 30          # 注釈は int でも、64 bit に入らない
label: str = 42               # type: ignore  # 注釈と違う型


class Sensor:
    reading: float

    def __init__(self) -> None:
        self.reading = 20     # float の注釈に int（PEP 484 では正しい）


def readings() -> Iterator[float]:
    yield 1
    yield 2.5


def apply(f: Callable[[int], int], x: Any) -> Any:
    return f(x)


def big() -> Any:
    return 10 ** 30
