"""Rate limiting with a clock that you pass in."""

from .window import FixedWindowLimiter

__all__ = ["FixedWindowLimiter"]
