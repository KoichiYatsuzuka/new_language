# py_auto_init_field.ar / py_auto_init_field_error.ar が使う Python のモジュール（例題）


class Counter:
    def __init__(self, n: int) -> None:
        self.n = n

    def bump(self) -> None:
        self.n += 1


def make(n: int) -> Counter:
    return Counter(n)
