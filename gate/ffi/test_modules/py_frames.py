"""py_frames_error.ar が使う: Arrow の関数を呼び、その先の例外を通す。"""


def leaf():
    raise ValueError("from python")


def call_leaf():
    leaf()


def apply(f, x):
    return f(x)


def outer(f, x):
    return apply(f, x)


def swallow(f, x):
    try:
        return f(x)
    except Exception as e:
        return str(e)
