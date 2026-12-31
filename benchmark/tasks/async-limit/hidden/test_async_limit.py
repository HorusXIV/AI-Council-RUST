import asyncio

import pytest

from jobpool import JobPool


def test_results_follow_job_order():
    async def main():
        pool = JobPool(4)

        def make_job(delay, value):
            async def job():
                await asyncio.sleep(delay)
                return value

            return job

        jobs = [make_job(0.03, "slow"), make_job(0.01, "fast"), make_job(0.02, "middle")]
        async with asyncio.timeout(1):
            return await pool.run_all(jobs)

    assert asyncio.run(main()) == ["slow", "fast", "middle"]


def test_limit_is_never_exceeded():
    async def main():
        pool = JobPool(2)
        active = 0
        peak = 0

        async def job():
            nonlocal active, peak
            active += 1
            peak = max(peak, active)
            await asyncio.sleep(0.01)
            active -= 1
            return peak

        async with asyncio.timeout(1):
            await pool.run_all([job for _ in range(7)])
        return peak

    assert asyncio.run(main()) == 2


def test_failed_run_gives_place_back():
    async def main():
        pool = JobPool(1)

        async def fail():
            raise ValueError("boom")

        with pytest.raises(ValueError, match="boom"):
            async with asyncio.timeout(0.5):
                await pool.run(fail)

        async def ok():
            return "ok"

        async with asyncio.timeout(0.5):
            return await pool.run(ok)

    assert asyncio.run(main()) == "ok"


def test_run_cancelled_by_timeout_gives_place_back():
    async def main():
        pool = JobPool(1)
        started = asyncio.Event()

        async def slow():
            started.set()
            await asyncio.sleep(10)

        with pytest.raises(TimeoutError):
            async with asyncio.timeout(0.05):
                await pool.run(slow)

        async def ok():
            return "ok"

        async with asyncio.timeout(0.5):
            return await pool.run(ok)

    assert asyncio.run(main()) == "ok"


def test_run_cancelled_as_task_gives_place_back():
    async def main():
        pool = JobPool(1)
        started = asyncio.Event()

        async def slow():
            started.set()
            await asyncio.sleep(10)

        task = asyncio.create_task(pool.run(slow))
        await asyncio.wait_for(started.wait(), 0.5)
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task

        async def ok():
            return 7

        async with asyncio.timeout(0.5):
            return await pool.run(ok)

    assert asyncio.run(main()) == 7


def test_run_all_failure_finishes_others_and_releases_places():
    async def main():
        pool = JobPool(2)
        successes = []
        failures = 0

        async def fail():
            nonlocal failures
            failures += 1
            raise RuntimeError("bad")

        def make_job(value):
            async def job():
                await asyncio.sleep(0.01)
                successes.append(value)
                return value

            return job

        jobs = [fail, make_job(1), fail, make_job(2)]
        with pytest.raises(RuntimeError, match="bad"):
            async with asyncio.timeout(1):
                await pool.run_all(jobs)
        assert sorted(successes) == [1, 2]
        assert failures == 2

        async def later():
            return "later"

        async with asyncio.timeout(0.5):
            return await pool.run(later)

    assert asyncio.run(main()) == "later"


def test_run_all_raises_first_error_in_job_order():
    async def main():
        pool = JobPool(3)

        def make_job(message, delay):
            async def job():
                await asyncio.sleep(delay)
                raise ValueError(message)

            return job

        jobs = [make_job("first", 0.02), make_job("second", 0.0)]
        with pytest.raises(ValueError, match="first"):
            async with asyncio.timeout(1):
                await pool.run_all(jobs)

    asyncio.run(main())


def test_cancelled_run_all_releases_places():
    async def main():
        pool = JobPool(1)
        started = asyncio.Event()

        async def slow():
            started.set()
            await asyncio.sleep(10)

        def make_job(value):
            async def job():
                return value

            return job

        task = asyncio.create_task(pool.run_all([slow, slow, make_job("never")]))
        await asyncio.wait_for(started.wait(), 0.5)
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task

        async def ok():
            return "ok"

        async with asyncio.timeout(0.5):
            return await pool.run(ok)

    assert asyncio.run(main()) == "ok"


def test_invalid_limit_is_rejected():
    with pytest.raises(ValueError):
        JobPool(0)
    with pytest.raises(ValueError):
        JobPool(-3)


def test_run_all_with_no_jobs():
    async def main():
        pool = JobPool(1)
        async with asyncio.timeout(0.5):
            return await pool.run_all([])

    assert asyncio.run(main()) == []
