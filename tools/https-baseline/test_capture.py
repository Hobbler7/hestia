import unittest

from capture import read_timings, summarize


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


if __name__ == "__main__":
    unittest.main()
