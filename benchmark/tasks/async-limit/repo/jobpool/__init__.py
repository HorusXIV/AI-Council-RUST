"""Run asynchronous jobs with a limit on how many run at once."""

import asyncio
from collections.abc import Awaitable, Callable, Sequence
from typing import Any, TypeVar

T = TypeVar("T")

__all__ = ["JobPool"]


class JobPool:
    """A shared pool that runs asynchronous jobs with a limit."""

    def __init__(self, limit: int) -> None:
        self.limit = limit
        self._free = asyncio.Semaphore(limit)

    async def run(self, job: Callable[[], Awaitable[T]]) -> T:
        """Wait for a free place, run one job, and return its result."""
        await self._free.acquire()
        result = await job()
        self._free.release()
        return result

    async def run_all(self, jobs: Sequence[Callable[[], Awaitable[T]]]) -> list[T]:
        """Run all jobs through the pool and return their results."""
        tasks = [asyncio.create_task(self.run(job)) for job in jobs]
        results: list[Any] = []
        for done in asyncio.as_completed(tasks):
            results.append(await done)
        return results
