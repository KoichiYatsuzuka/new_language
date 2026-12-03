# py_binding_checks.ar が使う Python のモジュール
from typing import Any, Callable, Iterator


class Box:
    def __init__(self, n: int) -> None:
        self.n = n


class Holder:
    n: int

    def __init__(self) -> None:
        self.n = 10 ** 30

    @property
    def prop(self) -> int:
        return 10 ** 30


# 宣言の型は `int` でも 64 bit に入らない値（読むところで OverflowError になる・open_bugs.md の #21）
big_value: int = 10 ** 30


def box() -> Any:
    return Box(1)


def text() -> str:
    return "t"


def call_with(f: Callable[[int], int]) -> int:
    return f(10 ** 30)


def numbers() -> Iterator[int]:
    yield 10 ** 30
