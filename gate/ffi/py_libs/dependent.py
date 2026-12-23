# py_dependent.ar / py_dependent_error.ar の相手: 前提条件を持つメソッドを呼ぶ・渡されたものを持ち続ける。
kept = []


def at(p, i):
    return p.at(i)


def item(p, i):
    return p[i]


def names(p):
    return [n for n in dir(p) if "checked" in n]


def keep(p):
    kept.append(p)


def bump():
    kept[0].n = 100


def call(f):
    f()


class Holder:
    def __init__(self):
        self.q = None

    def hold(self, q):
        self.q = q

    def poke(self):
        self.q.n = 100
