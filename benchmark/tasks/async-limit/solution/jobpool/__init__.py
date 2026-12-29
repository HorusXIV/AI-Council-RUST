"""Run asynchronous jobs with a limit on how many run at once."""

import asyncio
from collections.abc import Awaitable, Callable, Sequence
from typing import Any, TypeVar

T = TypeVar("T")

__all__ = ["JobPool"]


class JobPool:
    """A shared pool that runs asynchronous jobs with a limit."""

    def __init__(self, limit: int) -> None:
        if limit < 1:
            raise ValueError("limit must be at least 1")
        self.limit = limit
        self._free = asyncio.Semaphore(limit)

    async def run(self, job: Callable[[], Awaitable[T]]) -> T:
        """Wait for a free place, run one job, and return its result."""
        await self._free.acquire()
        try:
            return await job()
        finally:
            self._free.release()

    async def run_all(self, jobs: Sequence[Callable[[], Awaitable[T]]]) -> list[T]:
        """Run all jobs through the pool and return their results in job order."""
        results: list[T] = []
        first_error: BaseException | None = None

        async def capture(job: Callable[[], Awaitable[T]]) -> tuple[bool, Any]:
            try:
                return True, await self.run(job)
            except Exception as error:
                return False, error

        tasks = [asyncio.create_task(capture(job)) for job in jobs]
        try:
            outcomes = await asyncio.gather(*tasks)
        except asyncio.CancelledError:
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            raise
        for ok, value in outcomes:
            if ok:
                results.append(value)
            elif first_error is None:
                first_error = value
        if first_error is not None:
            raise first_error
        return results
