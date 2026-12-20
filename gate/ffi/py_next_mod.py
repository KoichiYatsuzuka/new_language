# py_next_mod.py — py_next.ar の補助: 型を宣言していない反復子・反復子でないオブジェクト（open_bugs.md の #23）


def gen():
    yield 1
    yield "two"


def from_list():
    return iter([10, 20])


class Count:
    """__next__ を持つ手書きの反復子。2 つ返したら StopIteration。"""

    def __init__(self):
        self.n = 0

    def __iter__(self):
        return self

    def __next__(self):
        self.n += 1
        if self.n > 2:
            raise StopIteration
        return self.n


class Broken:
    """__next__ が StopIteration 以外の例外を出す。"""

    def __iter__(self):
        return self

    def __next__(self):
        raise ValueError("broken next")


def a_list():
    return [1, 2]
