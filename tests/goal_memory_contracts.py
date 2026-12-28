#!/usr/bin/env python3
"""Real daemon IPC: user-approved goals and evidenced memory (P2).

A fresh profile and private socket per test. Model turns use the debug-only
fixture transport (no network, no credential). Goal fulfilment needs no model
at all. This is simulated-service evidence, not live API or native UI evidence.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import time
import unittest

import cognition_contracts as cog
import ipc_contracts as legacy

FULL = cog.FULL + ["cognition_proposal_v1"]
RECEIPTS = FULL + ["goal_receipts_v1"]
OBSERVATIONS = []


def candidate(content, scope="task", kind="preference", supersedes=None, refs=None):
    return {"scope": scope, "kind": kind, "content": content,
            "evidence_refs": refs or [], "supersedes": supersedes}


def reply(**overrides):
    d = {"mode": "reply", "utterance": "好的。", "gesture": None, "attention_ref": None,
         "evidence_refs": [], "proposal": None, "memory_candidates": [],
         "explanation": "按你的要求处理。"}
    d.update(overrides)
    return d


class GoalMemoryContracts(cog.CognitionContracts):
    def host(self, name, features=FULL):
        return super().host(name, features)

    def entries(self):
        path = self.profile / "memory.sqlite"
        if not path.exists():
            return []
        db = sqlite3.connect(f"file:{path}?mode=ro", uri=True)
        try:
            return db.execute(
                "SELECT scope,key,value,revision,origin,kind,source_refs FROM entries ORDER BY id"
            ).fetchall()
        finally:
            db.close()

    def goals_file(self):
        return json.loads((self.profile / "goals.json").read_text())

    def result(self, peer, proposal_id=None):
        return peer.until("cognition_proposal_result",
                          lambda r: r["proposal_id"] == proposal_id, timeout=5)["status"]

    def check_receipt(self, peer, request_id, context, status):
        self.assertEqual(peer.until("goal_action_result", timeout=5), dict(
            type="goal_action_result", request_id=request_id, context=context, status=status))

    def goal_notice(self, peer):
        return peer.until("cognition_notice", lambda row: row["notice"]["notice_id"].startswith("notice-goal-"),
                          timeout=5)["notice"]

    def proposals(self, peer, n):
        return [peer.until("cognition_proposal", timeout=5)["proposal"] for _ in range(n)]

    def approve(self, peer, p):
        peer.send(dict(type="cognition_proposal_approve", proposal_id=p["proposal_id"],
                       context=p["context"], digest=p["digest"]))
        return self.result(peer, p["proposal_id"])

    def test_explicit_watch_survives_restart_and_tells_the_body_in_another_terminal(self):
        # Watching needs no body. (A host that held the body before a restart
        # must first prove its retirement, which is outside this test.)
        frost = self.host("frost")
        ctx = frost.context("build", "alpha")
        frost.task("build", 3, "running")
        frost.send(dict(type="watch_task", context=ctx))
        self.assertEqual(self.result(frost), "goal_active")
        listed = frost.until("goals", lambda r: r["goals"], timeout=5)
        self.assertEqual([g["task_ref"] for g in listed["goals"]], ["task:build"])
        [goal] = self.goals_file()["goals"]
        self.assertEqual((goal["baseline_revision"], goal["status"]), (3, "active"))
        # Restart: the goal is durable, not chat memory.
        for p in self.peers:
            p.close()
        self.peers.clear()
        self.stop()
        self.start()
        frost = self.host("frost")
        frost.context("build", "alpha")
        ember = self.host("ember")
        ember.acquire()
        notes = ember.context(None, None, pane="notes")
        frost.task("build", 3, "failed")
        notice = self.goal_notice(ember)
        self.assertEqual(notice["context"], notes)
        self.assertIn("task:build 失败了", notice["text"])
        self.assertEqual(notice["evidence_refs"], ["evt:task:build:3:failed"])
        ember.send(dict(type="cognition_notice_displayed", notice_id=notice["notice_id"]))
        self.none_within(frost, "cognition_notice", 0.5)
        [goal] = self.goals_file()["goals"]
        self.assertEqual((goal["status"], goal["delivered"]), ("fulfilled", True))
        # Told once: a later run does not repeat it.
        frost.task("build", 4, "failed")
        self.none_within(ember, "cognition_notice", 0.5)
        OBSERVATIONS.append(dict(test="watch_restart", notice=notice["notice_id"]))

    def test_watch_notice_retries_a_cleared_context_until_the_native_host_confirms_display(self):
        frost = self.host("frost")
        ctx = frost.context("build", "alpha")
        frost.task("build", 3, "running")
        frost.send(dict(type="watch_task", context=ctx))
        self.assertEqual(self.result(frost), "goal_active")
        frost.until("goals", lambda row: row["goals"])
        ember = self.host("ember")
        ember.acquire()
        first_context = ember.context(None, None, pane="notes")
        frost.task("build", 3, "succeeded")
        first = self.goal_notice(ember)
        self.assertEqual(first["context"], first_context)
        self.none_within(ember, "cognition_notice", 0.3)
        self.assertFalse(self.goals_file()["goals"][0]["delivered"])

        # The card was cleared by a context switch before it was drawn.
        second_context = ember.context(None, None, pane="other-notes")
        retry = self.goal_notice(ember)
        self.assertEqual(retry["context"], second_context)
        self.assertEqual(retry["evidence_refs"], first["evidence_refs"])
        frost.send(dict(type="cognition_notice_displayed", notice_id=retry["notice_id"]))
        self.none_within(ember, "cognition_notice", 0.3)
        self.assertFalse(self.goals_file()["goals"][0]["delivered"])
        ember.send(dict(type="cognition_notice_displayed", notice_id=retry["notice_id"]))
        self.none_within(ember, "cognition_notice", 0.3)
        self.assertTrue(self.goals_file()["goals"][0]["delivered"])
        ember.context(None, None, pane="final-notes")
        self.none_within(ember, "cognition_notice", 0.3)

    def test_terminal_command_watch_notice_uses_a_readable_result_and_exact_evidence(self):
        frost = self.host("frost")
        ember = self.host("ember")
        ember.acquire()
        ember.context(None, None, pane="notes")
        for revision, status, expected in [(1, "succeeded", "成功了"), (2, "failed", "失败了")]:
            task = f"gtk-shell:forge-window:pane:{revision}"
            ctx = frost.context(task, None, revision=revision)
            frost.task(task, revision, "running")
            frost.send(dict(type="watch_task", context=ctx))
            self.assertEqual(self.result(frost), "goal_active")
            frost.task(task, revision, status)
            notice = self.goal_notice(ember)
            self.assertEqual(notice["text"], f"你让我盯着的终端命令{expected}。")
            self.assertEqual(notice["task_ref"], f"task:{task}")
            self.assertEqual(notice["evidence_refs"], [f"evt:task:{task}:{revision}:{status}"])
            if status == "failed":
                self.assertIn("确认输出", notice["explanation"])
            ember.send(dict(type="cognition_notice_displayed", notice_id=notice["notice_id"]))

    def test_goal_notice_waits_for_the_body_host_instead_of_another_terminal(self):
        frost = self.host("frost")
        ctx = frost.context("build", "alpha")
        frost.send(dict(type="watch_task", context=ctx))
        self.assertEqual(self.result(frost), "goal_active")
        # The body is in a terminal that cannot show notices.
        old = self.host("anvil", cog.FULL[:3])
        old.acquire()
        old.context("notes", None, pane="notes")
        frost.task("build", 1, "failed")
        self.none_within(frost, "cognition_notice", 0.8)
        [goal] = self.goals_file()["goals"]
        self.assertEqual((goal["status"], goal["delivered"]), ("fulfilled", False))

    def test_eva_proposals_become_goals_and_memory_only_after_approval(self):
        first = reply(mode="offer_help", utterance="我可以盯着这次构建，结束时告诉你。",
                      proposal={"kind": "watch_task", "target_ref": "task:build",
                                "summary": "盯着 build"},
                      memory_candidates=[candidate("工作时少聊天，完成再说",
                                                   refs=["evt:task:build:3:running"])],
                      evidence_refs=["evt:task:build:3:running"])
        self.provider([{"status": 200, "body": cog.envelope(first)},
                       {"status": 200, "body": cog.envelope(reply())}])
        frost = self.host("frost")
        frost.acquire()
        ctx = frost.context("build", "alpha")
        frost.task("build", 3, "running")
        self.assertEqual(self.ask(frost, ctx, "t1")["status"], "generated")
        got = {p["change"]["kind"]: p for p in self.proposals(frost, 2)}
        self.assertEqual(sorted(got), ["remember", "watch_task"])
        watch, remember = got["watch_task"], got["remember"]
        self.assertEqual(remember["context"], ctx)
        self.assertEqual(remember["change"]["source_refs"], ["evt:task:build:3:running"])
        # Nothing exists before approval.
        self.assertEqual(self.entries(), [])
        self.assertFalse((self.profile / "goals.json").exists())
        # A forged digest is refused and changes nothing.
        frost.send(dict(type="cognition_proposal_approve", proposal_id=watch["proposal_id"],
                        context=ctx, digest="0" * 64))
        self.assertEqual(self.result(frost, watch["proposal_id"]), "proposal_stale")
        self.assertFalse((self.profile / "goals.json").exists())
        self.assertEqual(self.approve(frost, remember), "remembered")
        [(scope, key, value, rev, origin, kind, refs)] = self.entries()
        self.assertEqual((scope, value, rev, origin, kind),
                         ("task:build", "工作时少聊天，完成再说", 1, "eva_suggestion", "preference"))
        self.assertEqual(json.loads(refs), ["evt:task:build:3:running"])
        frost.send(dict(type="memory_use", context=ctx,
                        scopes=[dict(kind="task", id="build")]))
        self.assertEqual(frost.until("memory_result")["status"], "retrieval_scopes_updated")
        # The authorized turn cites it with its provenance.
        self.ask(frost, ctx, "t2")
        data = self.requests()[1]["input"][2]["content"][0]["text"]
        self.assertIn("工作时少聊天，完成再说", data)
        self.assertIn("eva_suggestion", data)
        OBSERVATIONS.append(dict(test="proposals", memory_origin=origin))

    def test_approved_watch_proposal_reports_the_outcome_locally(self):
        first = reply(mode="offer_help", utterance="要我盯着吗？",
                      proposal={"kind": "watch_task", "target_ref": "task:build",
                                "summary": "盯着 build"})
        self.provider([{"status": 200, "body": cog.envelope(first)}])
        frost = self.host("frost")
        frost.acquire()
        ctx = frost.context("build", "alpha")
        frost.task("build", 2, "succeeded")
        self.ask(frost, ctx, "t1")
        [watch] = self.proposals(frost, 1)
        self.assertEqual(self.approve(frost, watch), "goal_active")
        [goal] = self.goals_file()["goals"]
        # Run 2 was already done: the goal is for the next run.
        self.assertEqual(goal["baseline_revision"], 3)
        self.assertEqual(goal["origin"]["kind"], "approved_suggestion")
        frost.task("build", 3, "succeeded")
        notice = self.goal_notice(frost)
        self.assertIn("成功了（第 3 次运行）", notice["text"])
        self.assertEqual(len(self.requests()), 1, "the outcome needed no model call")

    def test_declined_or_stale_proposals_are_never_recalled(self):
        responses = [reply(memory_candidates=[candidate("我讨厌长回复")]),
                     reply(memory_candidates=[candidate("我喜欢深色主题", kind="note")]),
                     reply()]
        self.provider([{"status": 200, "body": cog.envelope(r)} for r in responses])
        frost = self.host("frost")
        frost.acquire()
        ctx = frost.context("build", "alpha")
        self.ask(frost, ctx, "t1")
        [p1] = self.proposals(frost, 1)
        frost.send(dict(type="cognition_proposal_decline", proposal_id=p1["proposal_id"]))
        self.assertEqual(self.result(frost, p1["proposal_id"]), "declined")
        self.ask(frost, ctx, "t2")
        [p2] = self.proposals(frost, 1)
        # The pane moved on: approval needs the exact original context.
        frost.context("build", "alpha", 2)
        self.assertEqual(self.approve(frost, p2), "proposal_stale")
        self.assertEqual(self.entries(), [])
        self.ask(frost, frost.context("build", "alpha", 3), "t3")
        data = self.requests()[2]["input"][2]["content"][0]["text"]
        self.assertNotIn("长回复", data)
        self.assertNotIn("深色主题", data)

    def test_project_context_prefers_recently_reviewed_correction(self):
        self.provider([{"status": 200, "body": cog.envelope(reply())} for _ in range(2)])
        host = self.host("reviewed-project-memory")
        host.acquire()
        ctx = host.context("build", "alpha")
        scope = dict(kind="project", id="alpha")

        def save(key, value, revision=None):
            review = legacy.DaemonContracts.propose(self, host, ctx, dict(
                operation="put", scope=scope, key=key, value=value,
                source_event_id="user-review", expected_revision=revision, expires_at=None))
            self.assertEqual(legacy.DaemonContracts.approve(self, host, ctx, review), "committed")

        for index in range(5):
            save(f"decision-{index}", f"original project decision {index}")
        # Modification time is in milliseconds and is the authoritative order.
        time.sleep(.01)
        save("decision-0", "reviewed oldest project decision", 1)
        host.send(dict(type="memory_use", context=ctx, scopes=[scope]))
        self.assertEqual(host.until("memory_result")["status"], "retrieval_scopes_updated")
        self.ask(host, ctx, "reviewed-project")
        data = self.requests()[0]["input"][2]["content"][0]["text"]
        self.assertIn("reviewed oldest project decision", data)
        self.assertNotIn("original project decision 0", data)

    def test_a_correction_replaces_the_memory_it_cites(self):
        responses = [reply(memory_candidates=[candidate("完成和失败都提醒我")]),
                     reply(memory_candidates=[candidate("只在失败时提醒我", supersedes="mem:1",
                                                        refs=["mem:1"])]),
                     reply()]
        self.provider([{"status": 200, "body": cog.envelope(r)} for r in responses])
        frost = self.host("frost")
        frost.acquire()
        ctx = frost.context("build", "alpha")
        self.ask(frost, ctx, "t1")
        [p1] = self.proposals(frost, 1)
        self.assertEqual(self.approve(frost, p1), "remembered")
        frost.send(dict(type="memory_use", context=ctx,
                        scopes=[dict(kind="task", id="build")]))
        self.assertEqual(frost.until("memory_result")["status"], "retrieval_scopes_updated")
        self.ask(frost, ctx, "t2")
        self.assertIn("完成和失败都提醒我", self.requests()[1]["input"][2]["content"][0]["text"])
        [fix] = self.proposals(frost, 1)
        self.assertIsNotNone(fix["change"]["supersedes"])
        self.assertEqual(fix["change"]["key"], p1["change"]["key"])
        self.assertEqual(self.approve(frost, fix), "remembered")
        [(_, _, value, rev, origin, _, _)] = self.entries()
        self.assertEqual((value, rev, origin), ("只在失败时提醒我", 2, "eva_suggestion"))
        self.ask(frost, ctx, "t3")
        data = self.requests()[2]["input"][2]["content"][0]["text"]
        self.assertIn("只在失败时提醒我", data)
        self.assertNotIn("完成和失败都提醒我", data)
        OBSERVATIONS.append(dict(test="correction", revision=rev))

    def test_reviewed_goal_actions_bind_the_pane_even_with_a_shared_project(self):
        host = self.host("frost", RECEIPTS)
        first = host.context("build", "alpha")
        host.send(dict(type="watch_task_reviewed", request_id="create", context=first))
        self.check_receipt(host, "create", first, "goal_active")
        listing = host.until("goals", lambda r: r["goals"], timeout=5)
        [goal] = listing["goals"]
        cancel = dict(type="goal_cancel_reviewed", goal_id=goal["goal_id"])
        original = (self.profile / "goals.json").read_bytes()

        # The watch is still visible in the new pane. A stale click must not stop it.
        current = host.context("lint", "alpha", pane="pane-b")
        host.until("goals", lambda r: r["context"] == current and r["goals"] == [goal])
        for index, stale in enumerate([first, dict(current, revision=2), dict(current, host_id="other")]):
            request_id = f"old-{index}"
            host.send(dict(cancel, context=stale, request_id=request_id))
            self.check_receipt(host, request_id, stale, "stale_context")
        host.send(dict(type="watch_task_reviewed", request_id="old-watch", context=first))
        self.check_receipt(host, "old-watch", first, "stale_context")
        self.assertEqual((self.profile / "goals.json").read_bytes(), original)

        other = self.host("ember", RECEIPTS)
        elsewhere = other.context("test", "beta", pane="pane-e")
        other.send(dict(cancel, context=elsewhere, request_id="foreign"))
        self.check_receipt(other, "foreign", elsewhere, "goal_not_visible")
        self.assertEqual((self.profile / "goals.json").read_bytes(), original)
        host.send(dict(cancel, context=current, request_id="stop"))
        self.check_receipt(host, "stop", current, "goal_cancelled")
        host.until("goals", lambda r: r["context"] == current and not r["goals"])
        self.none_within(host, "cognition_proposal_result", 0.15)

    def test_reviewed_watches_correlate_each_result_and_respect_lock(self):
        host = self.host("frost", RECEIPTS)
        host.acquire()
        empty = host.context(None, "alpha")
        host.send(dict(type="watch_task_reviewed", request_id="empty", context=empty))
        self.check_receipt(host, "empty", empty, "no_current_task")
        context = host.context("build", "alpha", revision=2)
        host.socket.sendall(b"".join(host.frame(dict(
            type="watch_task_reviewed", request_id=key, context=context)) for key in ["first", "again"]))
        self.check_receipt(host, "first", context, "goal_active")
        self.check_receipt(host, "again", context, "goal_already_active")
        self.assertEqual(len(self.goals_file()["goals"]), 1)
        desktop = cog.history_contracts.DesktopPeer(self.path, "desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        host.until("cognition_notice_withdrawn", timeout=5)
        host.send(dict(type="watch_task_reviewed", request_id="locked", context=context))
        self.check_receipt(host, "locked", context, "desktop_locked_or_unknown")

    def test_goal_receipts_are_opt_in_and_legacy_requests_keep_their_format(self):
        old = self.host("frost")
        context = old.context("build", "alpha")
        for kind, fields in [("watch_task_reviewed", {}), ("goal_cancel_reviewed", {"goal_id": "g"})]:
            old.send(dict(type=kind, request_id="without-feature", context=context, **fields))
            error = old.until("operation_error", lambda r: r["operation"] == "goal_action")
            self.assertEqual(error["reason"], "goal_receipts_not_negotiated")
        old.send(dict(type="watch_task", context=context))
        self.assertEqual(self.result(old), "goal_active")
        [goal] = old.until("goals", lambda r: r["goals"])["goals"]
        modern = self.host("ember", RECEIPTS)
        current = modern.context("lint", "alpha", pane="pane-e")
        modern.send(dict(type="goal_cancel", goal_id=goal["goal_id"]))
        self.assertEqual(self.result(modern), "goal_cancelled")
        modern.send(dict(type="watch_task", context=current))
        self.assertEqual(self.result(modern), "goal_active")
        self.none_within(modern, "goal_action_result", 0.15)

    def test_cancel_lock_and_negotiation(self):
        frost = self.host("frost")
        frost.acquire()
        ctx = frost.context("build", "alpha")
        frost.send(dict(type="watch_task", context=ctx))
        self.assertEqual(self.result(frost), "goal_active")
        goal_id = frost.until("goals", lambda r: r["goals"], timeout=5)["goals"][0]["goal_id"]
        # Another project's host cannot see or stop it.
        other = self.host("ember")
        other.context("lint", "beta", pane="pane-e")
        other.send(dict(type="goal_cancel", goal_id=goal_id))
        self.assertEqual(self.result(other), "goal_not_visible")
        frost.send(dict(type="goal_cancel", goal_id=goal_id))
        self.assertEqual(self.result(frost), "goal_cancelled")
        frost.task("build", 1, "failed")
        self.none_within(frost, "cognition_notice", 0.5)
        old = self.host("anvil", cog.FULL)
        old.send(dict(type="watch_task", context=old.context("t", "alpha", pane="pane-a2")))
        self.assertEqual(self.result(old), "proposal_not_negotiated")
        # Lock refuses approvals and new watches.
        desktop = cog.history_contracts.DesktopPeer(self.path, "desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        frost.until("cognition_notice_withdrawn", timeout=5)
        frost.send(dict(type="watch_task", context=ctx))
        self.assertEqual(self.result(frost), "desktop_locked_or_unknown")


def own_tests():
    names = sorted(n for n in GoalMemoryContracts.__dict__ if n.startswith("test_"))
    return unittest.TestSuite(GoalMemoryContracts(name) for name in names)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    if os.environ.get("XDG_SESSION_ID") != legacy.SESSION:
        parser.error("launch with XDG_SESSION_ID=" + legacy.SESSION)
    legacy.BINARY = args.binary.resolve(strict=True)
    result = unittest.TextTestRunner(verbosity=2).run(own_tests())
    report = dict(schema=1, scope=__doc__, passed=result.wasSuccessful(),
                  tests=result.testsRun,
                  failures=[str(t) for t, _ in result.failures + result.errors],
                  binary_sha256=hashlib.sha256(legacy.BINARY.read_bytes()).hexdigest(),
                  observations=OBSERVATIONS)
    args.report.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    raise SystemExit(0 if report["passed"] else 1)
