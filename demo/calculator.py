"""Простейший калькулятор для демонстрации редактирования Python."""

import operator


class Calculator:
    """Калькулятор арифметических выражений."""

    # Таблица операторов
    OPERATIONS = {
        "+": operator.add,
        "-": operator.sub,
        "*": operator.mul,
        "/": operator.truediv,
        "**": operator.pow,
    }

    def __init__(self, precision: int = 4):
        self.precision = precision
        self.history = []

    def evaluate(self, expression: str) -> float:
        """Вычисляет выражение и сохраняет его в историю."""
        result = self._compute(expression)
        self.history.append((expression, result))
        return round(result, self.precision)

    def _compute(self, expression: str) -> float:
        """Внутреннее вычисление с поддержкой скобок."""
        tokens = self._tokenize(expression)
        return self._parse_sum(tokens)

    def _tokenize(self, expression: str) -> list:
        """Разбивает выражение на токены."""
        tokens = []
        current = ""
        i = 0
        while i < len(expression):
            char = expression[i]
            if char.isdigit() or char == ".":
                current += char
            elif char in "+-*/()":
                if current:
                    tokens.append(float(current))
                    current = ""
                # Объединяем ** в один токен
                if char == "*" and expression[i + 1 : i + 2] == "*":
                    tokens.append("**")
                    i += 1
                else:
                    tokens.append(char)
            elif char.isspace():
                pass
            else:
                raise ValueError(f"Недопустимый символ: {char!r}")
            i += 1
        if current:
            tokens.append(float(current))
        return tokens

    def _parse_sum(self, tokens: list) -> float:
        """Парсер с приоритетом operators (сначала ^, затем */ , затем +-)."""
        if not tokens:
            return 0.0
        value = self._parse_term(tokens)
        while tokens and tokens[0] in ("+", "-"):
            op = tokens.pop(0)
            rhs = self._parse_term(tokens)
            value = self.OPERATIONS[op](value, rhs)
        return value

    def _parse_term(self, tokens: list) -> float:
        """Парсер для * и /."""
        value = self._parse_power(tokens)
        while tokens and tokens[0] in ("*", "/"):
            op = tokens.pop(0)
            rhs = self._parse_power(tokens)
            value = self.OPERATIONS[op](value, rhs)
        return value

    def _parse_power(self, tokens: list) -> float:
        """Парсер для ** (справа от него — скобки или число)."""
        value = self._parse_atom(tokens)
        if tokens and tokens[0] == "**":
            tokens.pop(0)
            rhs = self._parse_atom(tokens)
            value = self.OPERATIONS["**"](value, rhs)
        return value

    def _parse_atom(self, tokens: list) -> float:
        """Парсер для чисел и скобок."""
        if not tokens:
            raise ValueError("Неожиданный конец выражения")
        token = tokens.pop(0)
        if token == "(":
            value = self._parse_sum(tokens)
            if not tokens or tokens.pop(0) != ")":
                raise ValueError("Нескобированная скобка")
            return value
        if isinstance(token, float):
            return token
        raise ValueError(f"Неожиданный токен: {token!r}")

    def history_str(self) -> str:
        """Возвращает историю вычислений как строку."""
        return "\n".join(
            f"{expr} = {res}" for expr, res in self.history
        )
