"""gate/ffi/boundary_names.ar が使うモジュール"""


def call(f, x):
    return f(x)


def put(obj, value):
    obj.item = value


class Finder:
    def at(self, i: int) -> int:
        return i * 10
