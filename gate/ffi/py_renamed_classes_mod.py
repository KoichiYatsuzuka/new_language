"""py_renamed_classes.ar の部品: 名前を変えて import するクラスと例外。"""


class Animal:
    pass


class Dog(Animal):
    def __init__(self, n):
        self.n = n


class BarkError(Exception):
    pass


def bark(n):
    raise BarkError("woof %d" % n)
