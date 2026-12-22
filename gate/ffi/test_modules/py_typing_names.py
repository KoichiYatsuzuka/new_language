"""typing の関数（Union / Self …）と同じ名前の宣言を持つモジュール（py_typing_names.ar）。"""
from typing import Optional, Self, Union


class Font:
    size: Union[int, None] = 3

    def render(self, text: Union[str, bytes, None], scale: Union[int, float]) -> int:
        return 0 if text is None else len(text) * int(scale)

    def spacing(self, x: Optional[int] = None) -> Union[int, str]:
        return "none" if x is None else x

    def bigger(self) -> Self:
        return self

    def sizes(self) -> set[int]:
        return {1, 2}


# 組み込みの型と同じ名前の関数（注釈の `set[int]` とは無関係）
def set(name: str, value: Union[int, str]) -> str:
    return f"{name}={value}"
