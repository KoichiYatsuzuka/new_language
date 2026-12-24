"""gate/ffi/setattr_python.ar が使うモジュール"""

limit = 3


class Point:
    def __init__(self, x: int) -> None:
        self.x = x

    def area(self) -> float:
        return float(self.x)


class Sub(Point):
    pass


class Unhashable:
    __hash__ = None


def write_static(obj, value) -> str:
    try:
        obj.made = value
    except Exception as e:
        return type(e).__name__
    return "stored"
