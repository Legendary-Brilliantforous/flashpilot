"""Per-device log history from active and recently finished flash jobs."""

from __future__ import annotations

import threading

from python.core import jobs


def _start(manager, device_key):
    return manager.start_job(device_key, "Read Device Info", "ADB", "info")


def test_logs_for_device_returns_newest_lines_for_requested_device_only():
    manager = jobs.JobManager()
    first_a = _start(manager, "adb:A")
    job_b = _start(manager, "adb:B")
    second_a = _start(manager, "adb:A")

    first_a.append_log("A1")
    job_b.append_log("B1")
    first_a.append_log("A2")
    job_b.append_log("B2")
    second_a.append_log("A3")
    second_a.append_log("A4")

    assert manager.logs_for_device("adb:A", limit=3) == ["A2", "A3", "A4"]
    assert manager.logs_for_device("adb:B", limit=3) == ["B1", "B2"]


def test_logs_for_device_merges_finished_and_active_jobs():
    manager = jobs.JobManager()
    finished = _start(manager, "adb:A")
    finished.append_log("finished 1")
    finished.append_log("finished 2")
    assert manager.finish_job(finished.job_id, "COMPLETED") is True

    active = _start(manager, "adb:A")
    active.set_state("RUNNING")
    active.append_log("active 1")

    assert manager.logs_for_device("adb:A") == [
        "finished 1",
        "finished 2",
        "active 1",
    ]


def test_logs_for_device_rejects_non_positive_limits():
    manager = jobs.JobManager()
    job = _start(manager, "adb:A")
    job.append_log("line")

    for limit in (0, -1, -100):
        assert manager.logs_for_device("adb:A", limit=limit) == []


def test_logs_for_device_returns_empty_for_unknown_device():
    manager = jobs.JobManager()
    job = _start(manager, "adb:A")
    job.append_log("line")

    assert manager.logs_for_device("adb:unknown") == []


def test_module_level_logs_for_device_uses_shared_manager(monkeypatch):
    manager = jobs.JobManager()
    job = _start(manager, "adb:A")
    job.append_log("old")
    job.append_log("new")
    monkeypatch.setattr(jobs, "_manager", manager)

    assert jobs.logs_for_device("adb:A", limit=1) == ["new"]


def test_logs_for_device_does_not_deadlock_with_concurrent_start_and_finish():
    manager = jobs.JobManager()
    ready = threading.Barrier(3)
    failures = []

    def writer():
        try:
            ready.wait(timeout=5)
            for index in range(200):
                job = _start(manager, "adb:A")
                job.append_log(f"line {index}")
                manager.finish_job(job.job_id, "COMPLETED")
        except Exception as exc:
            failures.append(exc)

    def reader():
        try:
            ready.wait(timeout=5)
            for _ in range(200):
                manager.logs_for_device("adb:A", limit=25)
        except Exception as exc:
            failures.append(exc)

    threads = [
        threading.Thread(target=writer, daemon=True),
        threading.Thread(target=reader, daemon=True),
    ]
    for thread in threads:
        thread.start()
    ready.wait(timeout=5)
    for thread in threads:
        thread.join(timeout=10)

    assert all(not thread.is_alive() for thread in threads)
    assert failures == []
