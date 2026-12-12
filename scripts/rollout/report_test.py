#!/usr/bin/env python3
"""Unit tests of scripts/rollout/report, on made-up log lines.

    scripts/rollout/report_test.py
"""

import importlib.machinery
import importlib.util
import json
import unittest
from pathlib import Path

_loader = importlib.machinery.SourceFileLoader("report", str(Path(__file__).with_name("report")))
_spec = importlib.util.spec_from_loader("report", _loader)
report = importlib.util.module_from_spec(_spec)
_loader.exec_module(report)

A = "a" * 32
B = "b" * 32
C = "c" * 32
D = "d" * 32


def line(ts, uri="/", variant="new", reason="bucket", visitor="", status=200, **extra):
    entry = {"ts": ts, "request": {"uri": uri}, "status": status, "upstream_ms": 10}
    if variant:
        entry["variant"] = variant
    if reason:
        entry["reason"] = reason
    if visitor:
        entry["visitor"] = visitor
    entry.update(extra)
    return json.dumps(entry)


class LeavesOutOurTraffic(unittest.TestCase):
    def test_check_cookie_staging_ids_and_scripts_without_an_id(self):
        lines = [
            line(1, visitor=A, page="yes"),
            line(2, visitor=B, check="yes", page="yes"),
            line(3, uri="/?staging=1", visitor=C, page="yes"),
            # The same id's other requests go too, earlier ones included.
            line(0, uri="/about", visitor=C, page="yes"),
            line(4, uri="/_astro/x.js", reason="path"),
            line(5, uri="/robots.txt", variant="classic", reason="crawler", page="yes"),
        ]
        kept, excluded, _, _ = report.summarize(lines, None, None)
        self.assertEqual(sorted((r.ts, r.visitor) for r in kept), [(1, A), (5, "")])
        self.assertEqual(
            dict(excluded),
            {
                "check cookie": 1,
                "visitor asked for ?staging=1": 2,
                "no visitor id, not a page": 1,
            },
        )

    def test_a_staging_id_outside_the_range_still_counts_as_ours(self):
        lines = [line(1, uri="/?staging=1&x=2", visitor=A), line(100, visitor=A)]
        kept, excluded, _, _ = report.summarize(lines, 50, None)
        self.assertEqual(kept, [])
        self.assertEqual(excluded["visitor asked for ?staging=1"], 1)


class OptOuts(unittest.TestCase):
    def test_share_of_new_visitors_who_chose_classic_by_cohort(self):
        lines = [
            # Randomly assigned new, then chose classic.
            line(1, visitor=A),
            line(2, uri="/?variant=classic", variant="", reason="", status=302),
            line(3, variant="classic", reason="choice", visitor=A),
            # Randomly assigned new, stayed.
            line(1, visitor=B),
            line(2, visitor=B),
            # Opted in from the beta, stayed.
            line(1, variant="new", reason="choice", visitor=C),
            # Chose classic before ever seeing new: not an opt-out.
            line(1, variant="classic", reason="choice", visitor=D),
            line(2, variant="new", reason="choice", visitor=D),
        ]
        kept, _, choices, _ = report.summarize(lines, None, None)
        self.assertEqual(report.opt_outs(kept), {"bucket": (2, 1), "choice": (2, 0)})
        self.assertEqual(choices, {"classic": 1, "new": 0})


class SampleRatio(unittest.TestCase):
    def test_counts_randomly_assigned_visitors_only(self):
        lines = [
            line(1, variant="classic", visitor=A),
            line(1, visitor=B),
            line(1, variant="new", reason="choice", visitor=C),
            line(1, variant="classic", reason="choice", visitor=D),
        ]
        kept, _, _, _ = report.summarize(lines, None, None)
        self.assertEqual(report.bucketed_visitors(kept), {"classic": {A}, "new": {B}})


class V2OnlyPaths(unittest.TestCase):
    def test_count_only_in_the_reasons_table(self):
        lines = [
            line(1, variant="classic", visitor=A),
            line(2, uri="/og/x.png", reason="v2_only", visitor=A),
            line(1, uri="/og/y.png", reason="v2_only", visitor=B),
            line(3, visitor=B),
        ]
        kept, _, _, _ = report.summarize(lines, None, None)
        stats, reasons = report.variant_stats(kept)
        self.assertEqual(stats["new"]["visitors"], {B})
        self.assertEqual(stats["new"]["requests"], 1)
        self.assertEqual(reasons[("new", "v2_only")], 2)
        self.assertEqual(report.opt_outs(kept), {"bucket": (1, 0), "choice": (0, 0)})


class Report(unittest.TestCase):
    def test_prints_every_section(self):
        text = report.report([line(1, visitor=A, page="yes"), line(2, visitor=B, check="yes")], None, None, 10)
        self.assertIn("  randomly assigned  0.00% (0) of 1", text)
        self.assertIn("left out:", text)
        self.assertIn("check cookie", text)


if __name__ == "__main__":
    unittest.main(verbosity=2)
