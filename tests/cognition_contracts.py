#!/usr/bin/env python3
"""Real daemon IPC: decision v2 turns against a SIMULATED provider.

A fresh profile and private socket per test. The debug-only fixture transport
(EVA_COMPANION_FIXTURE_TRANSPORT=1) serves frozen Responses envelopes and records
request bodies; it opens no network connection and reads no credential. This is
"simulated service" evidence, not live API, native pixel or audio evidence.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import sys
import time
import unittest

import history_contracts
import ipc_contracts as legacy

FULL = ["withdrawal_resume_v1", "dialogue_history_v1", "voice_text_v1", "cognition_notice_v1"]

OBSERVATIONS = []


def envelope(decision, usage=(1800, 400)):
    return {
        "id": "fixture-not-live", "object": "response", "status": "completed",
        "error": None, "incomplete_details": None,
        "output": [
            {"type": "reasoning", "id": "rs_fixture", "summary": []},
            {"type": "message", "role": "assistant", "status": "completed",
             "content": [{"type": "output_text",
                          "text": json.dumps(decision, ensure_ascii=False)}]},
        ],
        "usage": {"input_tokens": usage[0], "output_tokens": usage[1],
                  "total_tokens": usage[0] + usage[1]},
    }


def decision(**overrides):
    d = {
        "mode": "report_status",
        "utterance": "build 第 3 次运行失败了。我只拿到了失败状态，没有错误输出；需要的话请选中错误文本给我看。",
        "gesture": "sit_at_anchor",
        "attention_ref": "task:build",
        "evidence_refs": ["evt:task:build:3:failed"],
        "proposal": {"kind": "request_context_access", "target_ref": "task:build",
                     "summary": "请选中并批准构建错误摘要"},
        "memory_candidates": [],
        "explanation": "只有失败回执，缺少错误详情。",
    }
    d.update(overrides)
    return d


class NoticePeer(history_contracts.HistoryPeer):
    """A modern host; geometry travels as host metadata like context."""

    def geometry(self, revision=1, safe=True):
        rect = dict(x=0.0, y=0.0, width=500.0, height=500.0)
        self.send(dict(type="host_metadata", connection_nonce=self.nonce,
                       admission_epoch=self.epoch,
                       metadata=dict(type="geometry", revision=revision, viewport=rect,
                                     candidates=[rect] if safe else [], exclusions=[])))


class CognitionContracts(legacy.DaemonContracts):
    def start(self):
        self.env["EVA_COMPANION_DESKTOP_EXE"] = os.path.realpath(sys.executable)
        super().start()

    def host(self, name, features=FULL):
        peer = NoticePeer(self.path, name, features)
        self.peers.append(peer)
        self.assertEqual(peer.features, features)
        return peer

    def none_within(self, peer, kind, seconds=1.0):
        # The harness raises AssertionError after other frames, or a socket
        # timeout when nothing at all arrives; both mean "not received".
        with self.assertRaises((AssertionError, TimeoutError)):
            peer.until(kind, timeout=seconds)

    def provider(self, responses, proactivity=None, **extra):
        """Restart the daemon with a v2 provider served by the fixture transport."""
        self.stop()
        self.profile.mkdir(mode=0o700, exist_ok=True)
        config = self.profile / "provider.json"
        config.write_text(json.dumps({
            "enabled": True, "provider": "openai_responses",
            "endpoint": "https://api.openai.com/v1/responses",
            "model": "gpt-6.1-sol", "structured_outputs": True,
            "max_output_tokens": 1024, "timeout_ms": 5000,
            "max_requests_per_session": 8, "decision": "v2",
            "reasoning_effort": "low", "daily_budget_usd": 0.5,
            **({"proactivity": proactivity} if proactivity else {}),
            **extra,
        }))
        config.chmod(0o600)
        (self.profile / "provider-fixture-responses.json").write_text(json.dumps(responses))
        self.env["EVA_COMPANION_FIXTURE_TRANSPORT"] = "1"
        self.start()

    def requests(self):
        path = self.profile / "provider-fixture-requests.jsonl"
        if not path.exists():
            return []
        return [json.loads(line) for line in path.read_text().splitlines() if line]

    def ask(self, host, context, turn, text="哪里出错了？"):
        host.send(dict(type="dialogue_start", turn_id=turn, context=context,
                       text=text, approved_selection=None))
        self.assertEqual(host.until("dialogue", lambda r: r["turn_id"] == turn)["status"],
                         "generating")
        return host.until("dialogue", lambda r: r["turn_id"] == turn, timeout=8)

    def body_host(self, name="frost", project="alpha"):
        host = self.peer(name)
        host.acquire()
        context = host.context("build", project)
        host.task("build", 3, "failed")
        host.pose("guard_failure")
        return host, context

    def test_grounded_v2_decision_drives_the_body_and_settles_budget(self):
        self.provider([{"status": 200, "body": envelope(decision())}])
        other = self.peer("ember")
        other.context("build-b", "beta")
        other.task("build-b", 9, "failed")
        host, context = self.body_host()
        # A03: facts alone never call the model.
        time.sleep(1.0)
        self.assertEqual(self.requests(), [])
        reply = self.ask(host, context, "t1")
        self.assertEqual(reply["status"], "generated")
        self.assertIn("build 第 3 次运行失败了", reply["reply"])
        self.assertIn("建议（尚未执行，需要你确认）", reply["reply"])
        self.assertIn("依据：evt:task:build:3:failed", reply["reply"])
        # The model chose to sit quietly; the local fact pose would be guard_failure.
        host.pose("sit")
        [request] = self.requests()
        self.assertEqual(request["text"]["format"]["name"], "eva_decision_v2")
        self.assertEqual(request["reasoning"], {"effort": "low"})
        self.assertFalse(request["store"])
        data = request["input"][2]["content"][0]["text"]
        self.assertIn("evt:task:build:3:failed", data)
        # A12: another project's failing task never reaches this snapshot.
        self.assertNotIn("build-b", data)
        self.assertNotIn("beta", data)
        ledger = json.loads((self.profile / "usage-ledger.json").read_text())
        self.assertEqual(ledger["reserved"], {})
        self.assertEqual(ledger["spent_micro_usd"], 1800 * 2 + 400 * 10)
        host.send(dict(type="dialogue_displayed", turn_id="t1"))
        OBSERVATIONS.append(dict(test="grounded", status=reply["status"],
                                 pose="sit", spent_micro_usd=ledger["spent_micro_usd"]))

    def test_forged_success_is_rejected_whole_and_body_keeps_local_fact(self):
        forged = decision(mode="reply", utterance="修好了！", gesture="celebrate_briefly",
                          evidence_refs=["evt:task:build:4:succeeded"], proposal=None)
        self.provider([{"status": 200, "body": envelope(forged)}])
        host, context = self.body_host()
        reply = self.ask(host, context, "t1")
        self.assertEqual(reply["status"], "decision_rejected_forged_evidence")
        self.assertIsNone(reply["reply"])
        self.assertEqual(host.reply_pose(), "guard_failure")
        history = json.loads((self.profile / "dialogue-index.json").read_text())
        self.assertNotIn("修好了", json.dumps(history, ensure_ascii=False))
        OBSERVATIONS.append(dict(test="forged", status=reply["status"]))

    def test_success_claim_without_success_fact_is_rejected(self):
        claim = decision(mode="reply", utterance="完成啦", gesture="celebrate_briefly",
                         proposal=None)
        self.provider([{"status": 200, "body": envelope(claim)}])
        host, context = self.body_host()
        reply = self.ask(host, context, "t1")
        self.assertEqual(reply["status"], "decision_rejected_unsupported_claim")
        self.assertEqual(host.reply_pose(), "guard_failure")

    def test_context_switch_returns_reply_to_origin_without_moving_the_body(self):
        self.provider([{"status": 200, "body": envelope(decision()), "delay_ms": 600}])
        host, context = self.body_host()
        host.send(dict(type="dialogue_start", turn_id="t1", context=context,
                       text="哪里出错了？", approved_selection=None))
        self.assertEqual(host.until("dialogue")["status"], "generating")
        host.context(None, None, 2, "pane-b")
        reply = host.until("dialogue", lambda r: r["turn_id"] == "t1", timeout=8)
        self.assertEqual(reply["status"], "generated_for_previous_context")
        self.assertEqual(reply["context"], context)
        self.assertNotEqual(host.reply_pose(), "sit")

    def test_cancel_and_provider_faults_apply_nothing(self):
        self.provider([
            {"status": 200, "body": envelope(decision()), "delay_ms": 3000},
            {"status": 429, "body": {"error": {"message": "secret-provider-text"}}},
            {"status": 200, "body": {"status": "incomplete", "output": [],
                                     "incomplete_details": {"reason": "max_output_tokens"}}},
        ])
        host, context = self.body_host()
        host.send(dict(type="dialogue_start", turn_id="t1", context=context,
                       text="哪里出错了？", approved_selection=None))
        self.assertEqual(host.until("dialogue")["status"], "generating")
        host.send(dict(type="dialogue_cancel", turn_id="t1"))
        self.assertEqual(host.until("dialogue", lambda r: r["turn_id"] == "t1",
                                    timeout=8)["status"], "provider_Cancelled")
        self.assertEqual(host.reply_pose(), "guard_failure")
        self.assertEqual(self.ask(host, context, "t2")["status"], "provider_RateLimited")
        self.assertEqual(self.ask(host, context, "t3")["status"], "provider_Incomplete")
        self.assertEqual(host.reply_pose(), "guard_failure")
        ledger = json.loads((self.profile / "usage-ledger.json").read_text())
        # No usage came back for any of them: each may have billed, so each
        # keeps its full reservation.
        self.assertEqual(ledger["unknown_billing"], 3)
        self.assertEqual(ledger["reserved"], {})

    def test_exhausted_budget_sends_nothing(self):
        self.provider([{"status": 200, "body": envelope(decision())}])
        self.stop()
        config = self.profile / "provider.json"
        data = json.loads(config.read_text())
        data["daily_budget_usd"] = 0.000001
        config.write_text(json.dumps(data))
        self.start()
        host, context = self.body_host()
        host.send(dict(type="dialogue_start", turn_id="t1", context=context,
                       text="哪里出错了？", approved_selection=None))
        self.assertEqual(host.until("dialogue")["status"], "provider_Budget")
        self.assertEqual(self.requests(), [])


class NoticeContracts(CognitionContracts):
    def notice_decision(self, **overrides):
        d = decision(mode="offer_help",
                     utterance="build 第 3 次运行失败了。要我交给当前 Agent 检查吗？",
                     gesture="guard_task",
                     proposal={"kind": "offer_agent_task", "target_ref": "task:build",
                               "summary": "检查失败原因"})
        d.update(overrides)
        return d

    def deliver(self):
        self.provider([{"status": 200, "body": envelope(self.notice_decision())}],
                      proactivity="companion")
        host = self.host("frost")
        host.acquire()
        context = host.context("build", "alpha")
        host.task("build", 3, "failed")
        notice = host.until("cognition_notice", timeout=5)["notice"]
        return host, context, notice

    def test_failure_notice_is_grounded_and_only_for_the_body_host(self):
        self.provider([{"status": 200, "body": envelope(self.notice_decision())}],
                      proactivity="companion")
        host = self.host("frost")
        host.acquire()
        context = host.context("build", "alpha")
        other = self.host("ember")
        other.context("lint", "alpha", pane="pane-e")
        host.task("build", 3, "failed")
        notice = host.until("cognition_notice", timeout=5)["notice"]
        self.assertEqual(notice["context"], context)
        self.assertEqual(notice["task_ref"], "task:build")
        self.assertEqual(notice["mode"], "offer_help")
        self.assertEqual(notice["evidence_refs"], ["evt:task:build:3:failed"])
        self.assertIn("build 第 3 次运行失败了", notice["text"])
        self.assertIn("尚未执行", notice["offer"])
        self.none_within(other, "cognition_notice", 0.5)
        [request] = self.requests()
        self.assertEqual(len(request["input"]), 2)
        self.assertIn("No user asked", request["input"][0]["content"][0]["text"])
        data = request["input"][1]["content"][0]["text"]
        self.assertIn('"untrusted_event"', data)
        self.assertIn("evt:task:build:3:failed", data)
        host.send(dict(type="cognition_notice_displayed", notice_id=notice["notice_id"]))
        # The same cause again soon is aggregated: no second request.
        host.task("build", 4, "failed")
        time.sleep(1.0)
        self.assertEqual(len(self.requests()), 1)
        ledger = json.loads((self.profile / "usage-ledger.json").read_text())
        self.assertEqual(ledger["background_spent_micro_usd"], 1800 * 2 + 400 * 10)
        history = (self.profile / "dialogue-index.json")
        self.assertFalse(history.exists() and "bg-" in history.read_text())
        OBSERVATIONS.append(dict(test="notice", notice_id=notice["notice_id"],
                                 background_spent=ledger["background_spent_micro_usd"]))

    def test_quiet_is_the_default(self):
        self.provider([{"status": 200, "body": envelope(self.notice_decision())}])
        host = self.host("frost")
        host.acquire()
        host.context("build", "alpha")
        host.task("build", 3, "failed")
        self.none_within(host, "cognition_notice")
        self.assertEqual(self.requests(), [])

    def test_body_host_without_the_feature_costs_nothing(self):
        self.provider([{"status": 200, "body": envelope(self.notice_decision())}],
                      proactivity="companion")
        host = self.host("anvil", FULL[:3])
        host.acquire()
        host.context("build", "alpha")
        host.task("build", 3, "failed")
        time.sleep(1.0)
        self.assertEqual(self.requests(), [])
        host.send(dict(type="cognition_notice_dismissed", notice_id="notice-1"))
        self.assertEqual(host.until("operation_error")["reason"], "notice_not_negotiated")

    def test_another_projects_failure_does_not_wake(self):
        self.provider([{"status": 200, "body": envelope(self.notice_decision())}],
                      proactivity="companion")
        body = self.host("forge")
        body.acquire()
        body.context("lint", "beta")
        other = self.host("ember")
        other.context("build", "alpha", pane="pane-e")
        other.task("build", 3, "failed")
        time.sleep(1.0)
        self.assertEqual(self.requests(), [])

    def test_silence_and_rejected_decisions_show_nothing(self):
        quiet = self.notice_decision(mode="silence", utterance="", proposal=None,
                                     gesture="sit_at_anchor")
        forged = self.notice_decision(evidence_refs=["evt:task:build:9:failed"])
        self.provider([{"status": 200, "body": envelope(quiet)},
                       {"status": 200, "body": envelope(forged)}], proactivity="companion")
        host = self.host("frost")
        host.acquire()
        host.context("build", "alpha")
        host.task("build", 3, "failed")
        # Silence may still move the body: sitting quietly beats the local guard pose.
        host.pose("sit")
        self.none_within(host, "cognition_notice", 0.5)
        host.context("test", "alpha", 2, "pane-b")
        host.task("test", 1, "failed")
        time.sleep(1.0)
        self.assertEqual(len(self.requests()), 2)
        self.none_within(host, "cognition_notice", 0.3)

    def test_notice_must_cite_the_fact_that_started_it(self):
        quiet = self.notice_decision(mode="silence", utterance="", proposal=None, gesture=None)
        # Valid evidence from the snapshot, but not this turn's trigger.
        off_topic = self.notice_decision(mode="reply", gesture=None, proposal=None,
                                         utterance="lint 之前也失败过。",
                                         evidence_refs=["evt:task:lint:1:failed"])
        self.provider([{"status": 200, "body": envelope(quiet)},
                       {"status": 200, "body": envelope(off_topic)}], proactivity="companion")
        host = self.host("frost")
        host.acquire()
        host.context("lint", "alpha")
        host.task("lint", 1, "failed")
        deadline = time.monotonic() + 3
        while len(self.requests()) < 1:
            self.assertLess(time.monotonic(), deadline)
            time.sleep(0.02)
        host.context("build", "alpha", 2)
        host.task("build", 3, "failed")
        while len(self.requests()) < 2:
            self.assertLess(time.monotonic(), deadline + 3)
            time.sleep(0.02)
        self.assertIn("evt:task:lint:1:failed", self.requests()[1]["input"][1]["content"][0]["text"])
        self.none_within(host, "cognition_notice", 1.0)

    def test_explicit_question_is_not_blocked_by_a_background_turn(self):
        self.provider([
            {"status": 200, "body": envelope(self.notice_decision()), "delay_ms": 1500},
            {"status": 200, "body": envelope(decision())},
        ], proactivity="companion")
        host = self.host("frost")
        host.acquire()
        context = host.context("build", "alpha")
        host.task("build", 3, "failed")
        deadline = time.monotonic() + 3
        while not self.requests():
            self.assertLess(time.monotonic(), deadline)
            time.sleep(0.02)
        reply = self.ask(host, context, "t1")
        self.assertEqual(reply["status"], "generated")
        self.none_within(host, "cognition_notice", 0.1)
        host.until("cognition_notice", timeout=5)

    def test_lock_withdraws_notices_and_dismissal_is_owned(self):
        host, context, notice = self.deliver()
        other = self.host("ember")
        other.send(dict(type="cognition_notice_dismissed", notice_id=notice["notice_id"]))
        desktop = history_contracts.DesktopPeer(self.path, "desktop")
        self.peers.append(desktop)
        desktop.lock(True)
        self.assertEqual(host.until("cognition_notice_withdrawn")["reason"],
                         "desktop_locked_or_unknown")
        self.assertEqual(other.until("cognition_notice_withdrawn")["reason"],
                         "desktop_locked_or_unknown")


def own_tests():
    suite = unittest.TestSuite()
    for cls in (CognitionContracts, NoticeContracts):
        names = sorted(n for n in cls.__dict__ if n.startswith("test_"))
        suite.addTests(cls(name) for name in names)
    return suite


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
