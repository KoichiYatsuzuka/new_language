# py_float_params.ar / py_float_params_error.ar が読む Python のモジュール（open_bugs.md の #60）
from collections.abc import Iterable, Mapping, Sequence
from typing import List, Optional, Tuple, Union

Coord = Tuple[float, float]


def total(p: tuple[float, float]) -> float:
    return p[0] + p[1]


def by_alias(p: Union[Coord, Sequence[float]]) -> float:
    return p[0] + p[1]


def opt(x: Optional[float] = None) -> str:
    return repr(x)


def either(x: "str | float") -> str:
    return repr(x)


def nested(p: Tuple[Coord, str]) -> str:
    return repr(p)


def seq(xs: Sequence[float]) -> str:
    return repr(list(xs))


def each(xs: Iterable[float]) -> str:
    return repr(list(xs))


def mapping(m: Mapping[str, float]) -> str:
    return repr(dict(m))


def exact(xs: List[float]) -> str:
    return repr(xs)


class Box:
    def __init__(self, size: Coord) -> None:
        self.w = size[0]

    def grow(self, by: Coord) -> float:
        return self.w + by[0]
