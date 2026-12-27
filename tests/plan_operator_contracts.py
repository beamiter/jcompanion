#!/usr/bin/env python3
"""Official local CLI and shared controller over real private daemon IPC."""
import argparse
from collections import deque
import hashlib
import json
import os
from pathlib import Path
import socket
import subprocess
import unittest

import plan_runtime_contracts as runtime
import ipc_contracts as legacy


class OperatorPeer(legacy.Peer):
    def __init__(self, path):
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.settimeout(3)
        self.socket.connect(str(path))
        self.name, self.boot, self.seq = "operator-fixture", "", 0
        self.clocked = False
        self.pending = deque()
        self.send(dict(type="operator_hello"))
        self.boot = self.until("operator_accepted")["boot_id"]


class OperatorContracts(runtime.PlanContracts):
    def cli(self, mode, plan_id, context, digest=None, *, options=()):
        context_file = self.root / "operator-context.json"
        context_file.write_text(json.dumps(context))
        command = [str(legacy.BINARY), mode, plan_id, "--context", str(context_file), "--socket", str(self.path)]
        if digest is not None:
            command += ["--confirm-digest", digest]
        command.extend(options)
        return subprocess.run(command, env=self.env, capture_output=True, text=True, timeout=20)

    def test_summary_filters_rows_and_tracks_only_unfinished_direct_dependencies(self):
        host, context, proposal, plan_id = self.prepare(tasks=[
            dict(id="fix", role="coding", description="Investigate build", dependencies=[]),
            dict(id="check", role="testing", description="Run tests", dependencies=[]),
            dict(id="merge", role="coding", description="Merge", dependencies=["check", "fix"]),
            dict(id="verify", role="testing", description="Verify result", dependencies=["merge"]),
        ])
        initial = self.cli("--plan-review", plan_id, context, options=["--state", "blocked"])
        self.assertEqual(initial.returncode, 0, initial.stderr)
        summary = json.loads(initial.stdout)
        self.assertEqual(summary, dict(
            plan_id=plan_id, state_filter="blocked", total=4, shown=2,
            counts=dict(ready=2, blocked=2, in_flight=0, completed=0, failed=0, cancelled=0, unknown=0),
            nodes=[
                dict(node_id="merge", state="blocked", waiting_for=[
                    dict(node_id="check", state="ready"), dict(node_id="fix", state="ready")]),
                dict(node_id="verify", state="blocked", waiting_for=[dict(node_id="merge", state="blocked")]),
            ],
        ))
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        active = self.cli("--plan-review", plan_id, context, options=["--state", "in_flight"])
        self.assertEqual(active.returncode, 0, active.stderr)
        self.assertEqual(json.loads(active.stdout)["nodes"], [
            dict(node_id="fix", state="in_flight", waiting_for=[])])
        self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": "summary-task"})
        self.status(host, operation, "summary-task", "completed", "passed")
        self.wait_op(operation, "succeeded")
        before = {name: (self.profile / name).read_bytes() for name in ("plans.json", "operations.json")}
        requests = self.requests()
        updated = self.cli("--plan-review", plan_id, context, options=["--summary", "--state", "blocked"])
        self.assertEqual(updated.returncode, 0, updated.stderr)
        summary["counts"].update(ready=1, completed=1)
        summary["nodes"][0]["waiting_for"].pop()
        self.assertEqual(json.loads(updated.stdout), summary)
        empty = self.cli("--plan-review", plan_id, context, options=["--state", "failed"])
        self.assertEqual(empty.returncode, 0, empty.stderr)
        self.assertEqual(json.loads(empty.stdout), dict(summary, shown=0, nodes=[], state_filter="failed"))
        self.assertEqual(self.requests(), requests)
        for name, content in before.items():
            self.assertEqual((self.profile / name).read_bytes(), content)

    def test_chinese_summary_escapes_ids_and_review_flags_cannot_retire(self):
        task_id = 'fix"\u202e'
        host, context, _, plan_id = self.prepare(tasks=[
            dict(id=task_id, role="coding", description="Private task", dependencies=[]),
            dict(id="verify", role="testing", description="Private result", dependencies=[task_id]),
        ])
        digest = self.read_plan(host, context, plan_id)["retirement_digest"]
        zh = self.cli("--plan-review", plan_id, context, options=["--zh", "--state", "blocked"])
        self.assertEqual(zh.returncode, 0, zh.stderr)
        self.assertEqual(zh.stdout.splitlines(), [
            f"计划 {plan_id} · 共 2 项 · 显示 1 项 · 筛选 受阻",
            "就绪 1 · 受阻 1 · 进行中 0 · 已完成 0 · 失败 0 · 已取消 0 · 待核实 0",
            r'  受阻 "verify" · 等待 就绪 "fix\"\u202e"',
        ])
        foreign = self.cli("--plan-review", plan_id, dict(context, project_id="other-project"), options=["--zh"])
        self.assertNotEqual(foreign.returncode, 0)
        self.assertEqual(foreign.stdout, "")
        self.assertIn("plan_scope_mismatch", foreign.stderr)
        plain = self.cli("--plan-review", plan_id, context, options=["--zh"])
        self.assertEqual(plain.returncode, 0, plain.stderr)
        self.assertIn('共 2 项 · 显示 2 项', plain.stdout)
        self.assertNotIn("\u202e", plain.stdout)
        self.assertNotIn("Private", plain.stdout)
        self.assertNotIn(digest, plain.stdout)
        for options in (["--state"], ["--state", "bogus"], ["--state", "ready", "--state", "blocked"],
                        ["--summary", "--summary"], ["--zh", "--zh"], ["--summary", "--retain-report"]):
            with self.subTest(options=options):
                invalid = self.cli("--plan-review", plan_id, context, options=options)
                self.assertNotEqual(invalid.returncode, 0)
                self.assertEqual(invalid.stdout, "")
                self.assertIn("usage:", invalid.stderr)
        for options in (["--summary"], ["--zh"], ["--state", "ready"]):
            with self.subTest(retire_options=options):
                refused = self.cli("--plan-retire", plan_id, context, digest, options=options)
                self.assertNotEqual(refused.returncode, 0)
                self.assertEqual(refused.stdout, "")
                self.assertIn("usage:", refused.stderr)
        self.assertEqual(self.read_plan(host, context, plan_id)["retirement_digest"], digest)
        self.assertEqual(self.ops(), [])

    def test_trace_follows_shortest_paths_and_deduplicates_shared_prerequisites(self):
        # review needs both builds. The direct edge to lint is shorter than via build-b.
        tasks = [
            ("source", []), ("lint", []), ("unrelated", []),
            ("build-a", ["source"]), ("build-b", ["source", "lint"]),
            ("review", ["build-b", "build-a", "lint"]), ("ship", ["review"]),
        ]
        _, context, _, plan_id = self.prepare(tasks=[
            dict(id=name, role="coding", description="Private task", dependencies=deps)
            for name, deps in tasks])
        before = (self.profile / "plans.json").read_bytes()
        requests = self.requests()

        def trace(name):
            result = self.cli("--plan-review", plan_id, context, options=["--trace", name])
            self.assertEqual(result.returncode, 0, result.stderr)
            for private in ("Private task", "unrelated", "digest", "proof", context["host_id"]):
                self.assertNotIn(private, result.stdout)
            return json.loads(result.stdout)

        self.assertEqual(trace("review"), dict(
            plan_id=plan_id, target=dict(node_id="review", state="blocked"),
            blockers=[
                dict(node_id="lint", state="ready", path=["review", "lint"]),
                dict(node_id="source", state="ready", path=["review", "build-b", "source"]),
            ],
            affected=[dict(node_id="ship", state="blocked", path=["ship", "review"])]))
        source = trace("source")
        self.assertEqual(source["blockers"], [])
        self.assertEqual([row["path"] for row in source["affected"]], [
            ["build-a", "source"], ["build-b", "source"],
            ["review", "build-a", "source"], ["ship", "review", "build-a", "source"]])
        self.assertEqual(trace("ship")["affected"], [])
        self.assertEqual((self.profile / "plans.json").read_bytes(), before)
        self.assertEqual(self.requests(), requests)
        self.assertEqual(self.ops(), [])

    def test_trace_uses_current_receipts_and_stops_at_completion(self):
        host, context, proposal, plan_id = self.prepare()
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        active = self.cli("--plan-review", plan_id, context, options=["--trace", "verify"])
        self.assertEqual(active.returncode, 0, active.stderr)
        self.assertNotIn(operation, active.stdout)
        self.assertEqual(json.loads(active.stdout)["blockers"], [
            dict(node_id="fix", state="in_flight", path=["verify", "fix"])])
        self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": "trace-task"})
        self.status(host, operation, "trace-task", "completed", "passed")
        self.wait_op(operation, "succeeded")
        for target, state in (("verify", "ready"), ("fix", "completed")):
            result = self.cli("--plan-review", plan_id, context, options=["--summary", "--trace", target])
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(json.loads(result.stdout), dict(
                plan_id=plan_id, target=dict(node_id=target, state=state), blockers=[], affected=[]))

    def test_trace_dense_graph_escapes_ids_and_refuses_invalid_review_options(self):
        # This DAG has over a billion paths to the first node.
        ids = ['base"\u202e'] + [f"node-{i}" for i in range(1, 32)]
        host, context, _, plan_id = self.prepare(tasks=[
            dict(id=name, role="coding", description="Private task", dependencies=ids[:i])
            for i, name in enumerate(ids)])
        digest = self.read_plan(host, context, plan_id)["retirement_digest"]
        result = self.cli("--plan-review", plan_id, context, options=["--trace", ids[-1]])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("\u202e", result.stdout)
        self.assertEqual(json.loads(result.stdout)["blockers"], [
            dict(node_id=ids[0], state="ready", path=[ids[-1], ids[0]])])
        zh = self.cli("--plan-review", plan_id, context, options=["--zh", "--trace", ids[0]])
        self.assertEqual(zh.returncode, 0, zh.stderr)
        self.assertIn("受此节点影响 · 31 项", zh.stdout)
        self.assertIn(r'"node-31" → "base\"\u202e"', zh.stdout)
        for hidden in (digest, "\u202e", "Private task", context["project_id"]):
            self.assertNotIn(hidden, zh.stdout)
        for options in (["--trace"], ["--trace", " "], ["--trace", "x" * 193],
                        ["--trace", ids[0], "--trace", ids[1]], ["--trace", "missing-node"],
                        ["--trace", ids[0], "--state", "ready"], ["--state", "ready", "--trace", ids[0]]):
            with self.subTest(options=options):
                rejected = self.cli("--plan-review", plan_id, context, options=options)
                self.assertNotEqual(rejected.returncode, 0)
                self.assertEqual(rejected.stdout, "")
                self.assertNotIn("missing-node", rejected.stderr)
        options = ["--trace", ids[0]]
        foreign = self.cli("--plan-review", plan_id, dict(context, pane_id="other"), options=options)
        retire = self.cli("--plan-retire", plan_id, context, digest, options=options)
        for refused in (foreign, retire):
            self.assertNotEqual(refused.returncode, 0)
            self.assertEqual(refused.stdout, "")
        self.assertEqual(self.read_plan(host, context, plan_id)["retirement_digest"], digest)
        self.assertEqual(self.ops(), [])

    def test_official_cli_displays_exact_proof_and_requires_observed_digest(self):
        host, context, proposal, plan_id = self.prepare()
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.receipt(host, operation, {"outcome": "task_created", "agent_task_id": "operator-task"})
        self.status(host, operation, "operator-task", "completed", "passed")
        self.wait_op(operation, "succeeded")
        before = {name: (self.profile / name).read_bytes() for name in ("plans.json", "operations.json")}
        review = self.cli("--plan-review", plan_id, context)
        self.assertEqual(review.returncode, 0, review.stderr)
        data = json.loads(review.stdout)
        self.assertEqual(data["context"], context)
        self.assertEqual(data["plan_id"], plan_id)
        fix = next(node for node in data["nodes"] if node["node_id"] == "fix")
        self.assertEqual(fix["operation_id"], operation)
        self.assertEqual(fix["proof"]["origin"], context)
        self.assertEqual(fix["proof"]["task_id"], "operator-task")
        self.assertEqual(fix["proof"]["owner_state"], "succeeded")
        self.assertGreaterEqual(fix["proof"]["report_revision"], 2)
        self.assertEqual(fix["proof"]["receipt"], dict(executor=context["host_id"], reference="operator-task", verified=True))
        digest = data["retirement_digest"]
        self.assertEqual(digest, self.read_plan(host, context, plan_id)["retirement_digest"])
        for name, content in before.items():
            self.assertEqual((self.profile / name).read_bytes(), content)
        missing = self.cli("--plan-retire", plan_id, context)
        self.assertNotEqual(missing.returncode, 0)
        self.assertEqual(missing.stdout, "")
        wrong = self.cli("--plan-retire", plan_id, context, "0" * 64)
        self.assertNotEqual(wrong.returncode, 0)
        self.assertIn("confirmation does not match", wrong.stderr)
        self.assertEqual(json.loads(wrong.stdout)["retirement_digest"], digest)
        for name, content in before.items():
            self.assertEqual((self.profile / name).read_bytes(), content)
        retired = self.cli("--plan-retire", plan_id, context, digest)
        self.assertEqual(retired.returncode, 0, retired.stderr)
        self.assertEqual(json.loads(retired.stdout)["retirement_digest"], digest)
        self.assertIn("plan_retired " + plan_id, retired.stderr)
        host.send(dict(type="plan_read", context=context, plan_id=plan_id))
        self.assertEqual(host.until("plan_result")["status"], "plan_not_found")

    def test_normal_cli_refuses_wrong_context_and_stale_revision_digest(self):
        host, context, _, plan_id = self.prepare()
        original = self.cli("--plan-review", plan_id, context)
        self.assertEqual(original.returncode, 0, original.stderr)
        digest = json.loads(original.stdout)["retirement_digest"]
        foreign = dict(context, project_id="other-project")
        wrong = self.cli("--plan-retire", plan_id, foreign, digest)
        self.assertNotEqual(wrong.returncode, 0)
        self.assertIn("plan_scope_mismatch", wrong.stderr)
        revised = dict(context, revision=context["revision"] + 1)
        stale = self.cli("--plan-retire", plan_id, revised, digest)
        self.assertNotEqual(stale.returncode, 0)
        fresh_review = json.loads(stale.stdout)
        self.assertEqual(fresh_review["context"], revised)
        self.assertNotEqual(fresh_review["retirement_digest"], digest)
        self.assertIn("confirmation does not match", stale.stderr)
        self.assertEqual(self.view(host, context, plan_id)["fix"]["state"], "ready")
        retired = self.cli("--plan-retire", plan_id, revised, fresh_review["retirement_digest"])
        self.assertEqual(retired.returncode, 0, retired.stderr)
        self.assertEqual(json.loads(retired.stdout)["context"], revised)

    def test_operator_role_cannot_dispatch_change_policy_or_claim_devices(self):
        host, context, proposal, plan_id = self.prepare()
        operator = OperatorPeer(self.path)
        self.peers.append(operator)
        requests = [dict(type="provider_set_mode", mode="local"), dict(type="memory_pause", paused=True),
            dict(type="session_lock", locked=True),
            dict(type="cognition_proposal_approve", context=context, proposal_id=proposal["proposal_id"], digest=proposal["digest"]),
            dict(type="plan_create", context=context, plan_json=self.read_plan(host, context, plan_id)["plan_json"])]
        for request in requests:
            operator.send(request)
            self.assertEqual(operator.until("operation_error")["reason"], "operator_plan_review_only")
        self.assertEqual(self.ops(), [])
        host.send(dict(type="plan_read", context=context, plan_id=plan_id))
        legacy_view = host.until("plan_view")
        self.assertNotIn("evidence_digest", legacy_view)
        self.assertTrue(all("proof" not in node for node in legacy_view["nodes"]))
        operator.send(dict(type="plan_read", context=context, plan_id=plan_id))
        self.assertEqual(operator.until("plan_view")["plan_id"], plan_id)
        operator.send(dict(type="hello", host=dict(id=operator.name, incarnation=1,
            surface_id="operator-claim", retirement="none")))
        self.assertEqual(operator.until("rejected")["reason"], "duplicate_hello")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        self.receipt(host, operation, {"outcome": "composer_closed"})
        self.wait_op(operation, "cancelled")

    def test_official_cli_shows_unresolved_owner_proof_without_retirement(self):
        host, context, proposal, plan_id = self.prepare()
        self.assertEqual(self.select(host, context, plan_id, "fix"), "plan_node_selected")
        self.assertEqual(self.approve(host, context, proposal), "handoff_sent")
        operation = host.until("agent_handoff")["handoff"]["operation_id"]
        host.close()
        self.peers.remove(host)
        self.wait_op(operation, "unknown")
        before = {name: (self.profile / name).read_bytes() for name in ("plans.json", "operations.json")}
        reviewed = self.cli("--plan-review", plan_id, context)
        self.assertEqual(reviewed.returncode, 0, reviewed.stderr)
        data = json.loads(reviewed.stdout)
        node = next(node for node in data["nodes"] if node["node_id"] == "fix")
        self.assertEqual(node["state"], "unknown")
        self.assertEqual(node["proof"]["owner_state"], "unknown")
        self.assertEqual(node["proof"]["origin"], context)
        self.assertIsNone(data["retirement_digest"])
        unresolved = self.cli("--plan-review", plan_id, context, options=["--state", "unknown"])
        self.assertEqual(unresolved.returncode, 0, unresolved.stderr)
        self.assertEqual(json.loads(unresolved.stdout)["nodes"], [
            dict(node_id="fix", state="unknown", waiting_for=[])])
        self.assertNotIn(operation, unresolved.stdout)
        trace = self.cli("--plan-review", plan_id, context, options=["--trace", "verify"])
        self.assertEqual(trace.returncode, 0, trace.stderr)
        self.assertEqual(json.loads(trace.stdout)["blockers"], [
            dict(node_id="fix", state="unknown", path=["verify", "fix"])])
        self.assertNotIn(operation, trace.stdout)
        refused = self.cli("--plan-retire", plan_id, context, "0" * 64)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("unresolved owner evidence", refused.stderr)
        for name, content in before.items():
            self.assertEqual((self.profile / name).read_bytes(), content)

    def test_official_cli_reads_all_bounded_proof_pages_for_large_plan(self):
        host, context, _, _ = self.prepare()
        graph = dict(schema_version=1, tasks=[dict(id=f"node-{index}-" + '"' * 180,
            role="coding", description="Reviewed unsent task", dependencies=[]) for index in range(32)])
        encoded = json.dumps(graph, separators=(",", ":"))
        self.assertLessEqual(len(encoded), 16 * 1024)
        host.send(dict(type="plan_create", context=context, plan_json=encoded))
        saved = host.until("plan_result")
        self.assertEqual(saved["status"], "plan_saved")
        plan_id = saved["plan_id"]
        review = self.cli("--plan-review", plan_id, context)
        self.assertEqual(review.returncode, 0, review.stderr)
        data = json.loads(review.stdout)
        self.assertEqual(len(data["nodes"]), 32)
        self.assertEqual(data["plan"], graph)
        result = self.cli("--plan-review", plan_id, context, options=["--summary"])
        self.assertEqual(result.returncode, 0, result.stderr)
        summary = json.loads(result.stdout)
        self.assertIsNone(summary["state_filter"])
        self.assertEqual(summary["counts"]["ready"], 32)
        self.assertEqual(summary["nodes"], [
            dict(node_id=task["id"], state="ready", waiting_for=[]) for task in graph["tasks"]])
        self.assertEqual(self.ops(), [])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    suite = unittest.TestSuite(OperatorContracts(name) for name in OperatorContracts.__dict__ if name.startswith("test_"))
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    args.report.write_text(json.dumps(dict(schema=1, passed=result.wasSuccessful(), tests=result.testsRun,
        failures=[str(test) for test, _ in result.failures + result.errors],
        binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest()), indent=2) + "\n")
    raise SystemExit(0 if result.wasSuccessful() else 1)
