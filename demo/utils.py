"""Вспомогательные функции для демо-проекта."""

import re


def format_result(expression: str, result: float) -> str:
    """Форматирует результат вычисления для вывода."""
    return f"{expression} = {result}"


def parse_expression(text: str) -> dict:
    """Разбирает простое арифметическое выражение на части.

    Возвращает словарь с числами и оператором.
    """
    match = re.match(r"^\s*(\d+)\s*([+\-*/])\s*(\d+)\s*$", text)
    if match is None:
        raise ValueError(f"Некорректное выражение: {text!r}")
    left, op, right = match.groups()
    return {"left": int(left), "operator": op, "right": int(right)}


def clamp(value: float, low: float, high: float) -> float:
    """Ограничивает значение диапазоном [low, high]."""
    return max(low, min(high, value))
