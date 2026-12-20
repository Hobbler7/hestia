from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from capture import collect, read_timings, stage_profiles, summarize
from compare import compare


class CaptureTests(unittest.TestCase):
    def test_reads_only_the_timing_target(self):
        text = """
[2026-12-19T10:00:00Z INFO hestia_core] paired on a private host
[2026-12-19T10:00:00Z DEBUG hestia_timing] request=3 op=artwork transport=https phase=total elapsed_ms=4.2 finished_ms=5.0 ok=true
[2026-12-19T10:00:00Z DEBUG hestia_timing] op=artwork_batch elapsed_ms=10.2 ok=true
[2026-12-19T10:00:00Z DEBUG hestia_timing] request=4 op=artwork elapsed_ms=5.0 ok=false
"""
        entries = read_timings(text)
        self.assertEqual([entry["op"] for entry in entries], ["artwork", "artwork_batch"])
        self.assertEqual(entries[0]["request"], 3)
        self.assertEqual(entries[0]["elapsed_ms"], 4.2)
        self.assertNotIn("private host", repr(entries))

    def test_groups_launch_and_resume_without_failed_samples(self):
        def run(launch, elapsed, ok=True):
            return {
                "workload": "stream", "launch_operation": launch, "ok": ok,
                "timings": [{"op": "first_frame_ready", "elapsed_ms": elapsed, "ok": True}],
            }

        rows = summarize([run("launch", 20), run("launch", 30), run("launch", 200, False), run("resume", 10)])
        self.assertEqual([row["samples"] for row in rows], [2, 1])
        self.assertEqual([row["median_ms"] for row in rows], [25, 10])
        self.assertEqual([row["p95_ms"] for row in rows], [30, 10])


    @patch("capture.capture", return_value={"ok": True})
    @patch("builtins.print")
    def test_alternates_builds_for_each_workload(self, _progress, capture):
        clients = {"baseline": ["before"], "candidate": ["after"]}
        workloads = [("status", ["status", "host"]), ("apps", ["apps", "host"])]
        reports = collect(clients, workloads, 2, 10)
        self.assertEqual(
            [(call.args[0][0], call.args[1]) for call in capture.call_args_list],
            [
                ("before", "status"), ("after", "status"),
                ("before", "apps"), ("after", "apps"),
                ("after", "status"), ("before", "status"),
                ("after", "apps"), ("before", "apps"),
            ],
        )
        self.assertEqual([row["iteration"] for row in reports["candidate"]], [1, 1, 2, 2])

    def test_both_builds_start_from_independent_profile_copies(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            original = root / "original"
            original.mkdir()
            for name in ("identity.json", "hosts.json", "settings.json"):
                (original / name).write_text(name)
            clients = {"baseline": ["before"], "candidate": ["after"]}
            stage_profiles(original, root, clients)
            baseline = Path(clients["baseline"][-1])
            candidate = Path(clients["candidate"][-1])
            self.assertEqual((candidate / "settings.json").read_text(), "settings.json")
            (baseline / "hosts.json").write_text("updated")
            self.assertEqual((candidate / "hosts.json").read_text(), "hosts.json")
            self.assertEqual((original / "hosts.json").read_text(), "hosts.json")

    def test_comparison_reports_reuse_and_checks_artwork_coverage(self):
        def make_report(revision, elapsed, reused):
            handshake = {"request": 1, "op": "applist", "transport": "https",
                         "phase": "tls_handshake", "elapsed_ms": 1.0, "ok": True}
            reuse = [{**handshake, "phase": "http_exchange_reused"}] if reused else []
            return {
                "fresh_client_process_each_run": True, "route": "lan", "rtt_ms": 2,
                "host_revision": "host", "client_revision": revision,
                "runs": [
                    {"iteration": 1, "workload": "status", "ok": True, "timings": [
                        handshake, {"op": "host_check", "elapsed_ms": elapsed, "ok": True},
                    ]},
                    {"iteration": 1, "workload": "apps", "ok": True, "artwork_requested": 1,
                     "artwork_received": 1, "timings": [
                         handshake, *reuse,
                         {"op": "app_list", "elapsed_ms": elapsed, "ok": True},
                         {"op": "artwork_batch", "elapsed_ms": elapsed, "ok": True},
                     ]},
                ],
            }

        before = make_report("before", 20, False)
        after = make_report("after", 10, True)
        apps = compare(before, after)["workloads"][0]
        self.assertEqual(apps["before"]["timing_ms"]["artwork_batch"]["median"], 20)
        self.assertEqual(apps["after"]["timing_ms"]["artwork_batch"]["median"], 10)
        self.assertEqual(apps["after"]["median_requests"]["http_exchange_reused"], 1)
        after["runs"][1]["artwork_received"] = 0
        with self.assertRaisesRegex(ValueError, "receive all requested artwork"):
            compare(before, after)


if __name__ == "__main__":
    unittest.main()
