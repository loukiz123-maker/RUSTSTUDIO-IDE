"""Пример проекта для демонстрации RustStudio.

Запустите IDE на этом каталоге:
    ruststudio --dir demo demo/main.py
"""

from calculator import Calculator
from utils import format_result, parse_expression


def main():
    """Точка входа демо."""
    print("RustStudio demo — калькулятор")

    calc = Calculator()
    expressions = [
        "2 + 3 * 4",
        "(10 - 4) / 2",
        "7 ** 2",
    ]

    for expr in expressions:
        result = calc.evaluate(expr)
        print(format_result(expr, result))

    # Парсинг выражения из строки
    value = parse_expression("42 + 8")
    print(f"Разобранное выражение: {value}")


if __name__ == "__main__":
    main()
