import http.client
import json
import os
import tempfile
import threading
import time
import unittest
from unittest import mock

from agent.memory_provider import spawn_context_thread
from letopis.client import LetopisClient, LetopisError, WriteQueue

from .fake import FakeLetopis, wait_for


class FailingStartTests(unittest.TestCase):
    def test_a_writer_that_cannot_start_leaves_the_entry_spooled(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = os.path.join(tmp, "letopis-spool", "spool.jsonl")
            attempts = []

            def spawn(target, *, name):
                attempts.append(name)
                raise RuntimeError("no threads")

            q = WriteQueue(LetopisClient("http://127.0.0.1:1", "t"), path, spawn)
            self.assertTrue(q.enqueue("/v1/turns", {"a": 1}))
            self.assertEqual(q.pending(), 1)
            self.assertIsNone(q._thread)
            self.assertTrue(q.enqueue("/v1/turns", {"a": 2}))  # tries again
            self.assertEqual(len(attempts), 2)


class ClientTests(unittest.TestCase):
    def setUp(self):
        self.fake = FakeLetopis()
        self.addCleanup(self.fake.close)
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.spool = os.path.join(self.tmp.name, "letopis-spool", "spool.jsonl")

    def queue(self, url=None, **kw):
        client = LetopisClient(url or self.fake.url, "secret-token")
        kw.setdefault("backoff_start", 0.01)
        kw.setdefault("flush_timeout", 2.0)
        q = WriteQueue(client, self.spool, spawn_context_thread, **kw)
        self.addCleanup(q.stop)
        return q

    def test_bearer_header_and_json_body(self):
        client = LetopisClient(self.fake.url, "secret-token")
        self.fake.reply("POST", "/v1/x", (200, {"ok": True}))
        self.assertEqual(client.post("/v1/x", {"a": 1}), {"ok": True})
        _, _, headers, body = self.fake.seen("POST", "/v1/x")[0]
        self.assertEqual(headers["Authorization"], "Bearer secret-token")
        self.assertEqual(body, {"a": 1})

    def test_error_carries_status_and_server_text(self):
        self.fake.reply("GET", "/v1/items/x", (404, {"error": "not found"}))
        client = LetopisClient(self.fake.url, "t")
        with self.assertRaises(LetopisError) as cm:
            client.get("/v1/items/x")
        self.assertEqual((cm.exception.status, str(cm.exception)), (404, "not found"))

    def test_500_then_200_delivers_once(self):
        self.fake.reply("POST", "/v1/turns", (500, {"error": "x"}), (200, {"stored": 1}))
        q = self.queue()
        q.enqueue("/v1/turns", {"n": 1})
        self.assertTrue(wait_for(lambda: q.pending() == 0))
        self.assertEqual(len(self.fake.seen("POST", "/v1/turns")), 2)
        self.assertEqual(os.path.getsize(self.spool), 0)

    def test_400_is_dropped_not_retried(self):
        self.fake.reply("POST", "/v1/turns", (400, {"error": "bad"}))
        q = self.queue()
        with self.assertLogs("letopis", "WARNING"):
            q.enqueue("/v1/turns", {"n": 1})
            self.assertTrue(wait_for(lambda: q.pending() == 0))
        self.assertEqual(len(self.fake.seen("POST", "/v1/turns")), 1)

    def test_auth_and_url_errors_stay_spooled_until_recovery(self):
        for status in (401, 403, 404, 405):
            with self.subTest(status=status):
                self.fake.requests.clear()
                self.fake.reply("POST", "/v1/turns", (status, {"error": "no"}))
                q = self.queue()
                with self.assertLogs("letopis", "WARNING") as logs:
                    q.enqueue("/v1/turns", {"n": status})
                    self.assertTrue(wait_for(lambda: len(self.fake.requests) >= 3))
                    self.assertEqual(q.pending(), 1)
                    self.fake.reply("POST", "/v1/turns", (200, {}))
                    self.assertTrue(wait_for(lambda: q.pending() == 0))
                self.assertEqual(len([m for m in logs.output if "failing" in m]), 1)
                self.assertTrue(any("work again" in m for m in logs.output))
                self.assertNotIn("secret-token", "".join(logs.output))
                q.stop()

    def test_413_and_422_are_dropped(self):
        for status in (413, 422):
            self.fake.reply("POST", "/v1/turns", (status, {"error": "no"}))
            q = self.queue()
            with self.assertLogs("letopis", "WARNING"):
                q.enqueue("/v1/turns", {"n": 1})
                self.assertTrue(wait_for(lambda: q.pending() == 0))
            q.stop()

    def test_429_is_retried(self):
        self.fake.reply("POST", "/v1/turns", (429, {"error": "slow"}), (200, {}))
        q = self.queue()
        q.enqueue("/v1/turns", {"n": 1})
        self.assertTrue(wait_for(lambda: q.pending() == 0))
        self.assertEqual(len(self.fake.seen("POST", "/v1/turns")), 2)

    def test_shutdown_with_server_down_keeps_spool_and_new_client_sends(self):
        down = FakeLetopis()
        url = down.url
        down.close()
        q = self.queue(url, flush_timeout=0.1)
        q.enqueue("/v1/turns", {"n": 1})
        q.enqueue("/v1/turns", {"n": 2})
        q.stop()
        with open(self.spool) as f:
            self.assertEqual([json.loads(l)["body"] for l in f], [{"n": 1}, {"n": 2}])
        q2 = self.queue()
        q2.start()
        self.assertTrue(wait_for(lambda: q2.pending() == 0))
        self.assertEqual([r[3] for r in self.fake.seen("POST", "/v1/turns")], [{"n": 1}, {"n": 2}])

    def test_spool_cap_drops_oldest(self):
        down = FakeLetopis()
        url = down.url
        down.close()
        q = self.queue(url, cap=3, flush_timeout=0.05)
        with self.assertLogs("letopis", "WARNING"):
            for n in range(5):
                q.enqueue("/p", {"n": n})
        self.assertEqual(q.pending(), 3)

    def test_token_newline_is_stripped_and_sent(self):
        client = LetopisClient(self.fake.url + "/ \n", "secret-token\n")
        self.fake.reply("GET", "/v1/x", (200, {}))
        client.get("/v1/x")
        self.assertEqual(self.fake.seen("GET", "/v1/x")[0][2]["Authorization"],
                         "Bearer secret-token")

    def test_value_and_http_errors_become_letopis_error(self):
        client = LetopisClient(self.fake.url, "t")
        for exc in (ValueError("bad header secret-token"), http.client.BadStatusLine("x")):
            with mock.patch("letopis.client._OPENER.open", side_effect=exc):
                with self.assertRaises(LetopisError) as cm:
                    client.get("/v1/x")
            self.assertEqual(cm.exception.status, 0)
            self.assertNotIn("secret-token", str(cm.exception))

    def test_writer_survives_unexpected_exception(self):
        q = self.queue()
        self.fake.reply("POST", "/v1/turns", (200, {}))
        with mock.patch.object(q._client, "post", side_effect=[RuntimeError("boom"), {}]):
            with self.assertLogs("letopis", "WARNING"):
                q.enqueue("/v1/turns", {"n": 1})
                self.assertTrue(wait_for(lambda: q.pending() == 0))

    def test_stop_returns_within_budget_while_a_request_hangs(self):
        self.fake.delay["/v1/turns"] = 5
        q = self.queue(flush_timeout=0.3)
        q.enqueue("/v1/turns", {"n": 1})
        self.assertTrue(wait_for(lambda: self.fake.seen("POST", "/v1/turns")))
        t = time.monotonic()
        q.stop()
        self.assertLess(time.monotonic() - t, 0.8)
        self.assertEqual(q.pending(), 1)

    def test_restart_never_runs_two_writers(self):
        self.fake.delay["/v1/turns"] = 5
        q = self.queue(flush_timeout=0.1)
        q.enqueue("/v1/turns", {"n": 1})
        self.assertTrue(wait_for(lambda: self.fake.seen("POST", "/v1/turns")))
        q.stop()
        q.start()
        self.fake.release.set()
        self.assertTrue(wait_for(lambda: q.pending() == 0))
        writers = [t for t in threading.enumerate() if t.name == "letopis-writer"]
        self.assertEqual(len(writers), 1)
        q.stop()

    def test_enqueue_appends_and_a_batch_rewrites_once(self):
        down = FakeLetopis()
        url = down.url
        down.close()
        q = self.queue(url, flush_timeout=0.05)
        q.enqueue("/p", {"n": 0})
        with mock.patch.object(q, "_save", wraps=q._save) as save:
            for n in range(1, 6):
                q.enqueue("/p", {"n": n})
            self.assertEqual(save.call_count, 0)  # appends only
            with open(self.spool) as f:
                self.assertEqual(len(f.readlines()), 6)
        q.stop()
        # server back: all six go out in one batch and the spool is rewritten once
        self.fake.reply("POST", "/p", (200, {}))
        q2 = self.queue()
        with mock.patch.object(q2, "_save", wraps=q2._save) as save:
            q2.start()
            self.assertTrue(wait_for(lambda: q2.pending() == 0))
            self.assertEqual(save.call_count, 1)
        self.assertEqual(os.path.getsize(self.spool), 0)

    def test_redirect_is_refused_and_token_goes_nowhere_else(self):
        other = FakeLetopis()
        self.addCleanup(other.close)
        self.fake.reply("GET", "/v1/x", (302, {}))
        original = self.fake.server.RequestHandlerClass

        class Redirect(original):
            def _handle(self):
                self.send_response(302)
                self.send_header("Location", other.url + "/v1/x")
                self.send_header("Content-Length", "0")
                self.end_headers()

            do_GET = _handle

        self.fake.server.RequestHandlerClass = Redirect
        with self.assertRaises(LetopisError) as cm:
            LetopisClient(self.fake.url, "secret-token").get("/v1/x")
        self.assertEqual(cm.exception.status, 302)
        self.assertEqual(other.requests, [])

    def test_enqueue_does_not_cut_the_backoff_short(self):
        down = FakeLetopis()
        url = down.url
        down.close()
        q = self.queue(url, backoff_start=0.3, flush_timeout=0.05)
        q.enqueue("/p", {"n": 0})
        self.assertTrue(wait_for(lambda: q._thread is not None))
        time.sleep(0.05)
        calls = []
        real = q._client.post
        q._client.post = lambda *a, **k: (calls.append(time.monotonic()), real(*a, **k))[1]
        for n in range(5):
            q.enqueue("/p", {"n": n})
            time.sleep(0.02)
        time.sleep(0.12)
        self.assertEqual(calls, [])  # still inside the first 0.3 s back-off

    def test_spool_lines_that_are_not_requests_are_skipped_once(self):
        os.makedirs(os.path.dirname(self.spool))
        with open(self.spool, "w") as f:
            f.write('{"path": "/p", "body": {"n": 1}}\n[1, 2]\n"x"\n{"path": 3}\nnot json\n')
        with self.assertLogs("letopis", "WARNING") as logs:
            q = self.queue()
        self.assertEqual(q.pending(), 1)
        self.assertEqual(len(logs.output), 1)

    def test_retired_queue_refuses_and_never_writes(self):
        q = self.queue()
        q.retire()
        self.assertFalse(q.enqueue("/p", {}))
        self.assertFalse(os.path.exists(self.spool))
        self.assertEqual([t for t in threading.enumerate() if t.name == "letopis-writer"], [])

    def test_works_again_is_logged_only_after_a_success(self):
        self.fake.reply("POST", "/p", (500, {}), (500, {}), (200, {}))
        q = self.queue()
        with self.assertLogs("letopis", "WARNING") as logs:
            q.enqueue("/p", {})
            self.assertTrue(wait_for(lambda: q.pending() == 0))
        self.assertEqual(len([m for m in logs.output if "work again" in m]), 1)

    def test_no_works_again_after_a_half_good_batch(self):
        down = FakeLetopis()
        url = down.url
        down.close()
        q = self.queue(url, flush_timeout=0.05)
        q.enqueue("/p", {"n": 1})
        q.enqueue("/p", {"n": 2})
        q.stop()
        self.fake.reply("POST", "/p", (200, {}), (500, {}))
        q2 = self.queue(backoff_start=5, flush_timeout=0.05)
        with self.assertLogs("letopis", "WARNING") as logs:
            q2.start()
            self.assertTrue(wait_for(lambda: q2.pending() == 1))
            time.sleep(0.05)
        self.assertEqual(len([m for m in logs.output if "work again" in m]), 0)
        self.assertEqual(len([m for m in logs.output if "failing" in m]), 1)


if __name__ == "__main__":
    unittest.main()
