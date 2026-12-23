# py_value_templates.ar が使う: Python から来た値を値テンプレートに書く


class Dog:
    def __init__(self, n: int) -> None:
        self.n = n


def name(i: int) -> str:
    return "age" if i == 0 else "b"


def scale() -> float:
    return 0.5


def call(q) -> float:
    return q.real()


def meet(q, other) -> float:
    return q.meet(other)
