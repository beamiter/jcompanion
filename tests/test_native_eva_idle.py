#!/usr/bin/env python3
"""CPU and residency accounting tests without native windows or real processes."""

import copy
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

import native_eva_idle as idle


class Clock:
    def __init__(self):
        self.now = 0.0

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds


class Process:
    def __init__(self, pid, executable, role):
        self.pid, self.executable, self.role = pid, executable, role

    def poll(self):
        return None


class Fixture:
    def __init__(
        self, seconds=65, overhead=0.4996, owner_fault=None, process_fault=None
    ):
        self.clock = Clock()
        self.seconds = seconds
        self.overhead = overhead
        self.owner_fault = owner_fault
        self.process_fault = process_fault
        self.sessions = []
        self.end_owner_reads = 0

    def session(self, args):
        fixture = self

        class Session:
            def __init__(self):
                self.temp = TemporaryDirectory()
                self.root = Path(self.temp.name)
                self.env = {}
                self.closed = False
                self.index = len(fixture.sessions)
                self.binaries = {
                    args.host[0][0]: self.root / "frontend",
                    "jcompaniond": self.root / "daemon",
                }
                self.binary_hashes = {
                    args.host[0][0]: "frontend-hash",
                    "jcompaniond": "daemon-hash",
                }
                directory = self.root / "config" / args.host[0][0]
                directory.mkdir(parents=True)
                (directory / "config.toml").write_text("eva_companion_enabled = true\n")
                self.host_processes = {}
                self.token = {
                    "host_id": args.host[0][0] + "-fixture",
                    "epoch": 1,
                    "incarnation": 1,
                    "boot_id": "boot",
                    "surface_id": "body",
                }
                fixture.sessions.append(self)

            def start_display(self):
                pass

            def launch(self, *args):
                self.daemon = Process(30, self.binaries["jcompaniond"], "daemon")
                return self.daemon

            def launch_host(self, index):
                name = args.host[0][0]
                self.host_processes[name] = Process(
                    10 + self.index,
                    self.binaries[name],
                    "enabled" if hasattr(self, "daemon") else "disabled",
                )

            def journal(self):
                state = {
                    "phase": "active",
                    "possible_body": copy.deepcopy(self.token),
                    "target": None,
                    "revoke_intent": False,
                }
                if fixture.owner_fault:
                    fixture.owner_fault(fixture, state)
                return state

            def close(self):
                self.closed = True
                self.temp.cleanup()

        return Session()

    def counters(self, process):
        ticks = round(
            (self.overhead if process.role == "enabled" else 0) * self.clock.now * 100
        )
        result = {
            "ticks": ticks,
            "start_ticks": process.pid * 100,
            "elapsed_clock": self.clock.now,
            "rss_kib": 1000,
            "controller_switches": 0,
        }
        if self.process_fault:
            self.process_fault(self, process, result)
        return result

    def run(self, enabled_first=False, affinity=lambda process: [0, 1]):
        args = SimpleNamespace(
            app="frost",
            binary=Path("/fake/frost"),
            daemon=Path("/fake/daemon"),
            wm=Path("/fake/jwm"),
            shell=None,
            seconds=self.seconds,
            thread_diagnostics=False,
            enabled_first=enabled_first,
        )
        with (
            patch.object(idle, "NativeSession", self.session),
            patch.object(idle, "cpu_set", affinity),
            patch.object(idle, "counters", self.counters),
            patch.object(
                idle, "process_executable", lambda process: process.executable
            ),
            patch.object(idle.time, "monotonic", self.clock.monotonic),
            patch.object(idle.time, "sleep", self.clock.sleep),
            patch.object(idle.os, "sysconf", return_value=10000),
            patch.object(idle.os, "getloadavg", return_value=(0, 0, 0)),
        ):
            return idle.measure(args)


class NativeIdleTests(unittest.TestCase):
    def test_aether_requires_a_real_shell_before_creating_displays(self):
        with self.assertRaisesRegex(ValueError, "--shell"):
            idle.measure(SimpleNamespace(app="aether", shell=None))

    def test_aether_requires_the_actual_native_owner_and_its_private_shell(self):
        session = SimpleNamespace(
            windows={"aether": "window"},
            host_processes={"aether": Process(21, Path("/private/aether"), "enabled")},
            command=lambda *args: SimpleNamespace(stdout="21\n"),
            root=Path("/private"),
            binaries={"jsh": Path("/private/bin/jsh")},
            aether_driver=None,
        )
        with patch.object(
            idle, "private_shell_ttys", return_value=[Path("/dev/pts/1")]
        ) as ttys:
            idle.check_aether(session, starting=True)
            ttys.assert_called_once_with(Path("/private/bin/jsh"), Path("/private"))
            session.aether_driver = object()
            with self.assertRaisesRegex(RuntimeError, "directly"):
                idle.check_aether(session, starting=False)
            session.aether_driver = None
            session.host_processes["aether"].pid = 22
            with self.assertRaisesRegex(RuntimeError, "directly"):
                idle.check_aether(session, starting=True)
            session.host_processes["aether"].pid = 21
            ttys.return_value = []
            with self.assertRaisesRegex(RuntimeError, "private shell"):
                idle.check_aether(session, starting=False)

    def test_reversing_startup_preserves_residency_and_subtraction_direction(self):
        control = Fixture(seconds=600, overhead=0.6).run()
        reverse = Fixture(seconds=600, overhead=0.6).run(enabled_first=True)
        self.assertEqual(control["launch_order"], ["disabled", "enabled"])
        self.assertEqual(reverse["launch_order"], ["enabled", "disabled"])
        self.assertEqual(reverse["residency"]["pid"], 10)
        self.assertEqual(control["residency"]["pid"], 11)
        self.assertEqual(control["metrics"], reverse["metrics"])
        self.assertEqual(reverse["foreground_overhead_percent_of_one_core"], 0.6)
        self.assertFalse(reverse["foreground_idle_target_met"])

    def test_cpu_affinity_is_reported_and_both_frontends_must_keep_the_same_set(self):
        report = Fixture().run()
        self.assertEqual(report["controller_allowed_cpus"]["enabled"], [0, 1])
        self.assertEqual(report["idle_runs"][0]["controller_allowed_cpus"], [0, 1])
        with self.assertRaisesRegex(RuntimeError, "different CPU affinities"):
            Fixture().run(affinity=lambda process: [process.pid])
        f = Fixture()
        with self.assertRaisesRegex(RuntimeError, "CPU affinity changed"):
            f.run(affinity=lambda process: [0] if f.clock.now > 5 else [0, 1])

    def test_disabled_baseline_does_not_launch_a_legacy_pet(self):
        original = "eva_companion_enabled = true\n"
        for enabled in (False, True):
            text = idle.idle_config(original, enabled)
            self.assertIn(f"eva_companion_enabled = {str(enabled).lower()}", text)
            self.assertEqual(text.count("ascii_organism_enabled = false"), 1)
            self.assertEqual(
                text,
                idle.idle_config(
                    original + "ascii_organism_enabled = false\n", enabled
                ),
            )
        with self.assertRaisesRegex(RuntimeError, "legacy"):
            idle.idle_config(original + "ascii_organism_enabled = true\n", False)
        with self.assertRaisesRegex(RuntimeError, "missing"):
            idle.idle_config("", False)

    def test_build_changed_between_launches_is_rejected(self):
        fixture = Fixture()
        make = fixture.session

        def changed(args):
            session = make(args)
            if session.index:
                session.binary_hashes["frost"] = "new-build"
            return session

        fixture.session = changed
        with self.assertRaisesRegex(RuntimeError, "different builds"):
            fixture.run()
        self.assertTrue(all(session.closed for session in fixture.sessions))

    def test_chunks_cover_full_interval_and_keep_original_aggregate_fields(self):
        fixture = Fixture()
        report = fixture.run()
        self.assertEqual(
            [chunk["elapsed_seconds"] for chunk in report["intervals"]], [30, 30, 5]
        )
        self.assertEqual(report["duration_seconds"], 65)
        self.assertEqual(len(report["idle_runs"]), 2)
        self.assertEqual(report["metrics"]["enabled"]["cpu_one_core_percent"], 0.5)
        self.assertFalse(report["foreground_idle_target_met"])
        self.assertTrue(report["residency"]["same_owner_verified"])
        self.assertGreaterEqual(report["residency"]["checks"], 67)
        for name in ["enabled", "disabled", "daemon"]:
            intervals = report["intervals"]
            if name != "daemon":
                run = next(
                    run
                    for run in report["idle_runs"]
                    if run["eva_enabled"] == (name == "enabled")
                )
                self.assertEqual(
                    intervals[0]["process_counters"][name]["ticks_before"],
                    run["cpu_ticks_before"],
                )
                self.assertEqual(
                    sum(
                        chunk["process_counters"][name]["ticks_after"]
                        - chunk["process_counters"][name]["ticks_before"]
                        for chunk in intervals
                    ),
                    run["cpu_ticks_after"] - run["cpu_ticks_before"],
                )
                self.assertAlmostEqual(
                    sum(
                        chunk["process_counters"][name]["elapsed_seconds"]
                        for chunk in intervals
                    ),
                    run["elapsed_seconds"],
                )
            self.assertEqual(intervals[-1]["end_seconds"], 65)
        self.assertTrue(all(session.closed for session in fixture.sessions))

    def test_threshold_uses_unrounded_cpu_and_strict_duration(self):
        report = Fixture(seconds=600, overhead=0.4996).run()
        self.assertEqual(report["foreground_overhead_percent_of_one_core"], 0.5)
        self.assertLess(
            report["foreground_overhead_percent_of_one_core_unrounded"], 0.5
        )
        self.assertTrue(report["foreground_idle_target_met"])
        self.assertFalse(
            Fixture(seconds=600, overhead=0.5).run()["foreground_idle_target_met"]
        )
        self.assertFalse(
            Fixture(seconds=600, overhead=0.5001).run()["foreground_idle_target_met"]
        )
        self.assertFalse(
            Fixture(seconds=599, overhead=0).run()["foreground_idle_target_met"]
        )

    def test_owner_change_between_chunk_boundaries_fails_and_closes_sessions(self):
        def fault(fixture, state):
            if 5 <= fixture.clock.now < 6:
                state["possible_body"]["epoch"] = 2

        fixture = Fixture(owner_fault=fault)
        with self.assertRaisesRegex(RuntimeError, "token changed"):
            fixture.run()
        self.assertTrue(all(session.closed for session in fixture.sessions))

    def test_recovery_or_pending_transfer_is_not_active_residency(self):
        for field, value in [
            ("phase", "awaiting_removal_proof"),
            ("target", {"host_id": "other"}),
            ("revoke_intent", True),
            ("possible_body", None),
        ]:

            def fault(fixture, state, field=field, value=value):
                if fixture.clock.now >= 5:
                    state[field] = value

            with (
                self.subTest(field=field),
                self.assertRaisesRegex(RuntimeError, "not the active"),
            ):
                Fixture(owner_fault=fault).run()

    def test_final_owner_check_detects_loss_after_last_counter_sample(self):
        def fault(fixture, state):
            if fixture.clock.now >= fixture.seconds + 3:
                fixture.end_owner_reads += 1
                if fixture.end_owner_reads == 2:
                    state["phase"] = "awaiting_removal_proof"

        with self.assertRaisesRegex(RuntimeError, "not the active"):
            Fixture(owner_fault=fault).run()

    def test_process_identity_checked_during_each_chunk_including_final_sample(self):
        for role in ["enabled", "disabled", "daemon"]:

            def fault(fixture, process, value, role=role):
                if process.role == role and fixture.clock.now >= fixture.seconds + 3:
                    value["start_ticks"] += 1

            with (
                self.subTest(role=role),
                self.assertRaisesRegex(RuntimeError, "process changed"),
            ):
                Fixture(process_fault=fault).run()

    def test_process_exit_or_executable_replacement_rejected(self):
        process = Process(1, Path("/archived"), "enabled")
        identities = {"enabled": {"pid": 1, "start_ticks": 100}}
        with (
            patch.object(process, "poll", return_value=7),
            self.assertRaisesRegex(RuntimeError, "exited"),
        ):
            idle.checked_sample(
                {"enabled": process}, identities, {"enabled": Path("/archived")}
            )
        fixture = Fixture()
        with (
            patch.object(idle, "counters", fixture.counters),
            patch.object(idle, "process_executable", return_value=Path("/replacement")),
            self.assertRaisesRegex(RuntimeError, "archived executable"),
        ):
            idle.checked_sample(
                {"enabled": process}, identities, {"enabled": Path("/archived")}
            )

    def test_metrics_use_each_process_elapsed_clock_and_validate_interval(self):
        before = {
            "enabled": {"ticks": 0, "elapsed_clock": 10, "controller_switches": 0}
        }
        after = {
            "enabled": {
                "ticks": 1,
                "elapsed_clock": 12,
                "controller_switches": 2,
                "rss_kib": 9,
            }
        }
        metrics = idle.sample_metrics(before, after, 100)
        self.assertEqual(metrics["enabled"]["cpu_one_core_percent_unrounded"], 0.5)
        after["enabled"]["elapsed_clock"] = 10
        with self.assertRaisesRegex(RuntimeError, "invalid process counter"):
            idle.sample_metrics(before, after, 100)


if __name__ == "__main__":
    unittest.main()
