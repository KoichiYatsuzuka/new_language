"""PEP 695 type parameters on functions, methods and classes (numpy 2.x writes its stubs this way; open_bugs.md #2)."""
from typing import Any, overload


class Base:
    def hello(self) -> str:
        return "hello"


class Box[T: (int, str)](Base):
    def __init__(self, value: T) -> None:
        self.value = value

    @overload
    def pick(self, x: str) -> str: ...

    @overload
    def pick[S: int](self, x: S, meta: dict[str, Any] = ...) -> S: ...

    def pick(self, x, meta=None):
        return x

    def same[U](self, x: U) -> U:
        return x

    def count(self, n: int) -> int:
        return n + 1


def ident[V](x: V, /) -> V:
    return x


def twice[
    W: (int, str),
](x: W) -> W:
    return x * 2
