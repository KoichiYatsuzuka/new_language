# native_py_declared_reads_mod.py — test_modules/native_py_declared_reads_module.ar が CPython で使うモジュール（open_bugs.md の #21・py_declared_reads_mod.py のコピー）。
# 注釈と違う値を、Python の変数・属性・property・Arrow の関数の引数・ジェネレータの要素・Arrow のオブジェクトのフィールドへ渡す。
from typing import Any, Callable, Iterator


class Box:
    def __init__(self, n: int) -> None:
        self.n = n


class Holder:
    n: int
    name: str
    ratio: float
    limit: int = 10 ** 30

    def __init__(self) -> None:
        self.n = 10 ** 30
        self.name = Box(1)  # type: ignore
        self.ratio = 2
        self.ok = 5

    @property
    def prop(self) -> int:
        return 10 ** 30

    @property
    def good(self) -> int:
        return 7


# 注釈を破る変数（Python は注釈を強制しない）
small: int = 3
big_value: int = 10 ** 30
wrong_value: int = "text"  # type: ignore
wrong_object: str = Box(3)  # type: ignore
whole: float = 2


def lying() -> int:
    return "text"  # type: ignore


def scores() -> list[int]:
    return [3, 4]


def spoil(xs, x: Any) -> None:
    xs.append(x)


def weights() -> dict[str, float]:
    return {"a": 2}


def huge() -> Any:
    """64 bit に入らない int（`Any` なので受け取るときは照合しない）。"""
    return 10 ** 30


def call_with(f: Callable[[int], int], x: Any) -> Any:
    return f(x)


def call_kw(f: Callable[..., Any], name: str, x: Any) -> Any:
    return f(**{name: x})


def add_to(obj: Any, x: Any) -> Any:
    return obj + x


def make(cls: Any, *args: Any) -> Any:
    return cls(*args)


def set_attr(obj: Any, name: str, value: Any) -> None:
    setattr(obj, name, value)


def py_list_of(*xs: Any) -> Any:
    return list(xs)


def numbers() -> Iterator[int]:
    yield 1
    yield 2


def big_numbers() -> Iterator[int]:
    yield 1
    yield 10 ** 30


def wrong_numbers() -> Iterator[int]:
    yield 1
    yield "two"  # type: ignore


def floats() -> Iterator[float]:
    yield 1
    yield 2.5
