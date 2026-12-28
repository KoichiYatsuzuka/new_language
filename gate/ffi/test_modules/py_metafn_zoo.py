# gate/ffi/py_metafn_class.ar が使う
from typing import List

LIMIT = 3


class Tag:
    n: int

    def __init__(self, n: int) -> None:
        self.n = n


class Dog:
    name: str

    def __init__(self, name: str) -> None:
        self.name = name
        self.tag = Tag(5)

    def tagged(self, t: Tag) -> int:
        return t.n + self.tag.n

    def make(self) -> Tag:
        return Tag(9)

    def names(self) -> List[str]:
        return [self.name]


class Loud:
    def __init__(self, name: str) -> None:
        self.name = name

    def bark(self, times: int = LIMIT) -> str:
        return self.name * times
