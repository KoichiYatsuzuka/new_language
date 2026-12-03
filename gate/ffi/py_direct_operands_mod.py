# py_direct_operands.ar が使う Python のモジュール（読む順を log に残す）
log: list[str] = []
# 注釈だけ（値は無いので、読むたびに `__getattr__` が呼ばれる）
right: str
one: str
two: str
three: str
four: str


class Base:
    pass


class Child(Base):
    pass


class Loud:
    """`==` のたびに log に残す。"""

    def __init__(self, n: int) -> None:
        self.n = n

    def __eq__(self, other: object) -> bool:
        log.append(f"eq {self.n}")
        return isinstance(other, Loud) and self.n == other.n


def read(name: str) -> str:
    log.append(name)
    return "v"


def shown() -> str:
    return " ".join(log)


def make(child: bool) -> Base:
    return Child() if child else Base()


def __getattr__(name: str) -> str:
    if name == "missing":
        raise AttributeError("no such name: missing")
    log.append("attr " + name)
    return "v"
