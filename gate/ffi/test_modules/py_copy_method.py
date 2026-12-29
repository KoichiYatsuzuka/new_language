"""A class with its own `copy` (gate/ffi/py_copy_method.ar)."""


class Doc:
    def __init__(self, n: int) -> None:
        self.n = n

    def copy(self, by: int) -> "Doc":
        return Doc(self.n + by)

    def number(self) -> int:
        return self.n
