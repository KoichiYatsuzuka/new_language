def kinds(d):
    return " ".join(f"{k}:{type(v).__name__}" for k, v in d.items())


def mixed():
    return {"a": [1, 2], "b": "x", "c": None}
