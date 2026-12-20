# py_private_members_mod.py — py_private_members.ar の補助: Arrow のインスタンスの private / protected のメンバーに Python から
# 触れようとする（open_bugs.md の #24）。エラーは文字列にして返す。


def try_read(o, name):
    try:
        return "read " + repr(getattr(o, name))
    except AttributeError as e:
        return "AttributeError: " + str(e)


def try_write(o, name, value):
    try:
        setattr(o, name, value)
        return "written"
    except AttributeError as e:
        return "AttributeError: " + str(e)


def try_call(o, name):
    try:
        return "called " + repr(getattr(o, name)())
    except AttributeError as e:
        return "AttributeError: " + str(e)


def has(o, name):
    return hasattr(o, name)


def visible(o):
    return [n for n in dir(o) if not n.startswith("_")]
