import json
from pathlib import Path
import runpy
import tempfile
import unittest

from native_eva_latency import (
    CORE, WORKSPACE_COMMIT_PREFIX, WORKSPACE_FACT_CLOCK, compositor_timing, match_animation,
    match_frame, saved_fact, trace_rows, workspace_commit,
)


class NativeLatencyCollection(unittest.TestCase):
    def test_compositor_phases_share_window_generation_counter_revision_and_swap(self):
        prefix = "DEBUG [jwm::backend::x11::compositor::frame_sync] frame feedback "
        frame = "Frame { window: 12, generation: 2, counter_id: 19, counter: 6 }"
        old = frame.replace("generation: 2", "generation: 1")
        lines = [prefix + f"stage=published monotonic_us=105 revision=7 frames={{12: {old}}}",
                 prefix + f"stage=sampled monotonic_us=111 revision=7 frames={{12: {frame}}}",
                 prefix + f"submitted {frame} drawn=120 swapped=140"]
        sample = {"event_id": "click-1", "marked_ns": 100_000, "frame": {"presented_ns": 140_000}}
        self.assertEqual(compositor_timing(lines, 12, [sample]), [])
        lines.append(prefix + f"stage=published monotonic_us=108 revision=7 frames={{12: {frame}}}")
        self.assertEqual(compositor_timing(lines, 12, [sample]), [{
            "event_id": "click-1", "window": 12, "revision": 7, "generation": 2,
            "counter_id": 19, "counter": 6, "published_ns": 108_000, "sampled_ns": 111_000,
            "drawn_ns": 120_000, "swapped_ns": 140_000,
        }])
        lines.append(prefix + f"submitted {old} drawn=123 swapped=140")
        self.assertEqual(compositor_timing(lines, 12, [sample]), [])

    def test_correlates_only_a_new_native_frame_from_the_exact_visible_state(self):
        marker = {"kind": "presentation", "metric": "local_fact", "value": 2,
                  "marked_ns": 110, "presented_ns": 150, "serial": 1, "surface_id": "test"}
        rows = [{**marker, "marked_ns": 90}, {**marker, "value": 3},
                {**marker, "serial": 0}, marker]
        sample = match_frame(rows, "local_fact", 2, 100, "first", set())
        self.assertEqual(sample["frame"]["event_id"], "first")
        self.assertEqual(sample["frame"]["presented_ns"], 150)
        self.assertIsNone(match_frame(rows, "local_fact", 2, 100, "second", {("test", 1)}))

    def test_compositor_submission_without_matching_presentation_does_not_pass_latency_gate(self):
        gate = runpy.run_path(str(CORE / "scripts/terminal-family-eva-candidate.py"))
        scenario = "click_local_feedback_p95_at_most_100ms"
        prefix = "DEBUG [jwm::backend::x11::compositor::frame_sync] frame feedback "
        report = {"clock": "CLOCK_MONOTONIC", "event_kind": "click", "workload": {"kind": "idle"},
                  "native_samples": []}
        trace, presented = [], []
        for serial in (1, 2):
            began = serial * 1_000_000
            frame = f"Frame {{ window: 12, generation: 2, counter_id: 19, counter: {serial} }}"
            mark_us = began // 1000 + 16
            trace.extend((prefix + f"stage=published monotonic_us={mark_us + 1} revision=7 frames={{12: {frame}}}",
                          prefix + f"stage=sampled monotonic_us={mark_us + 2} revision=7 frames={{12: {frame}}}",
                          prefix + f"submitted {frame} drawn={mark_us + 3} swapped={mark_us + 4}"))
            marker = {"kind": "presentation", "metric": "click", "value": 1,
                      "marked_ns": mark_us * 1000, "presented_ns": (mark_us + 4) * 1000,
                      "serial": serial, "surface_id": "native"}
            stale = dict(marker, marked_ns=began - 1)
            unrelated = dict(marker, value=2)
            self.assertIsNone(match_frame([stale, unrelated], "click", 1, began, f"click-{serial}", set()))
            presented.append(match_frame([marker], "click", 1, began, f"click-{serial}", set()))

        self.assertEqual(compositor_timing(trace, 12, report["native_samples"]), [])
        self.assertIsNone(gate["native_latency_result"](scenario, report))
        report["native_samples"] = presented
        self.assertEqual(len(compositor_timing(trace, 12, presented)), 2)
        self.assertEqual(gate["native_latency_result"](scenario, report), "passed")

    def test_an_interrupted_motion_mode_cannot_cover_the_requested_interval(self):
        rows = [dict(kind="motion", previous=None, mode="static", at_ns=1, submissions=0),
                dict(kind="motion", previous="static", mode="hidden", at_ns=2, submissions=0),
                dict(kind="motion", previous="hidden", mode="static", at_ns=3, submissions=1),
                dict(kind="motion", previous="static", mode="hidden", at_ns=12, submissions=2)]
        self.assertIsNone(match_animation(rows, "static", 10))
        self.assertIsNone(match_animation(rows, "static", 8, not_before=4))
        report = {"clock": "CLOCK_MONOTONIC", "animation_sample": match_animation(rows, "static", 8)}
        gate = runpy.run_path(str(CORE / "scripts/terminal-family-eva-candidate.py"))
        self.assertEqual(gate["animation_result"]("static_animation_submissions_zero", report), "failed")

    def test_trace_requires_the_observer_target_and_a_complete_record(self):
        result = {"kind": "ready", "clock": "CLOCK_MONOTONIC"}
        with tempfile.TemporaryDirectory() as scratch:
            log = Path(scratch) / "forge.log"
            record = "EVA_NATIVE_LATENCY " + json.dumps(result)
            log.write_text(f"[shell] {record}\n[eva_native_latency] {record}\n[eva_native_latency] {record}")
            self.assertEqual(trace_rows(log), [result])

    def test_fact_threshold_uses_bounds_of_the_acknowledged_durable_commit(self):
        gate = runpy.run_path(str(CORE / "scripts/terminal-family-eva-candidate.py"))
        scenario = "fact_visible_idle_p95_at_most_150ms"
        report = {"clock": "CLOCK_MONOTONIC", "event_kind": "local_fact",
                  "workload": {"kind": "idle"}, "native_samples": []}
        for serial in (1, 2):
            task_id = f"00000000-0000-4000-8000-{serial:012d}"
            event_id = f"fact-{serial}"
            native = {"control": None, "snapshot": {
                "id": 'jterm:task:v1:' + json.dumps(["host", "forge:/private/config", task_id]),
                "incarnation": "deadbeef-0000-4000-8000-deadbeef0000", "sequence": 1,
                "saved_draft": True, "live": False, "task": {"id": task_id, "status": "created"}}}
            fact = saved_fact({"Native": native}, task_id, 41_000_000)
            begun, marked, displayed = 1_000_000, 80_000_000, 171_000_000
            sample = {"event_id": event_id, "event_ns": begun, "marked_ns": marked,
                      "frame": {"event_id": event_id, "presented_ns": displayed, "serial": serial,
                                "protocol": "_NET_WM_FRAME_TIMINGS", "surface_id": "native"},
                      "workspace_fact": fact, "durable_to_presented_lower_bound_ns": 130_000_000,
                      "durable_to_presented_upper_bound_ns": 170_000_000}
            report["native_samples"].append(sample)
        verify = gate["native_latency_result"]
        self.assertEqual(verify(scenario, report), "unaccepted")
        report["native_samples"][0]["workspace_fact"]["acknowledged_ns"] = 2_000_000
        self.assertIsNone(verify(scenario, report))
        report["native_samples"][0]["durable_to_presented_lower_bound_ns"] = 169_000_000
        self.assertEqual(verify(scenario, report), "failed")

        with tempfile.TemporaryDirectory() as scratch:
            log = Path(scratch) / "workspace.log"
            entries = []
            for sample in report["native_samples"]:
                fact = sample["workspace_fact"]
                fact["acknowledged_ns"] = 41_000_000
                event = {key: fact[key] for key in ("task_id", "incarnation", "sequence")}
                event.update(clock="CLOCK_MONOTONIC", before_ns=30_000_000, after_ns=31_000_000)
                entries.append(event)
            log.write_text("".join(WORKSPACE_COMMIT_PREFIX + json.dumps(event) + "\n" for event in entries))
            report["workspace_commit_trace_sha256"] = gate["SHA256"](log)
            for sample in report["native_samples"]:
                fact = sample["workspace_fact"]
                fact["host_commit"] = workspace_commit(log, fact, sample["event_ns"])
                sample.update(durable_to_presented_lower_bound_ns=140_000_000,
                              durable_to_presented_upper_bound_ns=141_000_000)
            self.assertEqual(verify(scenario, report), "passed")
            self.assertTrue(gate["workspace_trace_matches"](log, report))
            log.write_text("")
            self.assertFalse(gate["workspace_trace_matches"](log, report))

    def test_available_fact_clock_requires_the_exact_commit_before_the_widget_update(self):
        gate = runpy.run_path(str(CORE / "scripts/terminal-family-eva-candidate.py"))
        scenario = "fact_visible_idle_p95_at_most_150ms"
        report = {"clock": "CLOCK_MONOTONIC", "event_kind": "local_fact",
                  "workload": {"kind": "idle"}, "native_samples": []}
        commits = []
        for serial in (1, 2):
            task_id = f"00000000-0000-4000-8000-{serial:012d}"
            incarnation = "deadbeef-0000-4000-8000-deadbeef0000"
            key = f"fact-{serial}"
            commit = {"task_id": task_id, "incarnation": incarnation, "sequence": 1,
                      "clock": "CLOCK_MONOTONIC", "before_ns": 30_000_000, "after_ns": 331_000_000}
            fact = {"kind": "workspace_saved_native_draft", "acknowledged_ns": 350_000_000,
                    "task_id": task_id, "incarnation": incarnation, "sequence": 1,
                    "workspace_id": "jterm:task:v1:" + json.dumps(["host", "forge:/private/config", task_id]),
                    "saved_draft": True, "live": False, "control": None, "status": "created",
                    "host_commit": commit}
            report["native_samples"].append({
                "event_id": key, "event_ns": 1_000_000, "marked_ns": 340_000_000,
                "frame": {"event_id": key, "presented_ns": 371_000_000, "serial": serial,
                          "protocol": "_NET_WM_FRAME_TIMINGS", "surface_id": "native"},
                "workspace_fact": fact, "durable_to_presented_lower_bound_ns": 40_000_000,
                "durable_to_presented_upper_bound_ns": 341_000_000,
                "fact_available_to_presented_ns": 40_000_000,
            })
            commits.append(commit)

        verify = gate["native_latency_result"]
        with tempfile.TemporaryDirectory() as scratch:
            log = Path(scratch) / "workspace.log"
            log.write_text("".join(WORKSPACE_COMMIT_PREFIX + json.dumps(commit) + "\n" for commit in commits))
            report["workspace_commit_trace_sha256"] = gate["SHA256"](log)
            self.assertEqual(verify(scenario, report), "unaccepted")
            report["fact_clock"] = WORKSPACE_FACT_CLOCK
            self.assertEqual(verify(scenario, report), "passed")
            self.assertTrue(gate["workspace_trace_matches"](log, report))
            digest = report.pop("workspace_commit_trace_sha256")
            self.assertIsNone(verify(scenario, report))
            report["workspace_commit_trace_sha256"] = digest
            sample = report["native_samples"][0]
            sample["workspace_fact"]["host_commit"]["after_ns"] = 341_000_000
            sample["durable_to_presented_lower_bound_ns"] = 30_000_000
            sample["fact_available_to_presented_ns"] = 30_000_000
            self.assertIsNone(verify(scenario, report))
            self.assertFalse(gate["workspace_trace_matches"](log, report))


if __name__ == "__main__":
    unittest.main()
