import asyncio

from jobpool import JobPool


def test_run_returns_result():
    async def main():
        pool = JobPool(2)

        async def job():
            await asyncio.sleep(0.001)
            return 42

        return await pool.run(job)

    assert asyncio.run(main()) == 42


def test_run_all_returns_all_results():
    async def main():
        pool = JobPool(2)

        def make_job(value):
            async def job():
                await asyncio.sleep(0.001)
                return value

            return job

        return sorted(await pool.run_all([make_job(n) for n in range(5)]))

    assert asyncio.run(main()) == [0, 1, 2, 3, 4]


def test_limit_is_respected():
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
            return active

        await pool.run_all([job for _ in range(6)])
        return peak

    assert asyncio.run(main()) == 2
