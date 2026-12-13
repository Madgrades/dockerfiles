#!/usr/bin/env python3
"""Tests of scripts/pin-course-db against a local git origin and a stand-in for gh, so no test
touches GitHub.

    scripts/pin-course-db_test.py

The stand-in serves releases from $FAKE_RELEASES (tag per line; a tag not listed doesn't exist),
reports every gate passed unless $FAKE_FAILED names the tag, fails every API call with HTTP 502 if
$FAKE_API_ERROR is set, and logs every call to $FAKE_LOG. `pr list` serves the PRs in the JSON file
$FAKE_PRS (none if unset), filtered by --head, --state and --author (the app's bot), through the
script's own --jq, and `api .../issues/N/comments` serves PR N's comments the way REST does.
"""

import json
import os
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("pin-course-db").resolve()
BOT = "245972076+madgrades-automator[bot]@users.noreply.github.com"

FAKE_GH = textwrap.dedent(
    """\
    #!/usr/bin/env bash
    echo "gh $*" >> "$FAKE_LOG"
    case "$1 $2" in
      "release download")
        tag=$3 out=
        while [[ $# -gt 0 ]]; do [[ $1 == --output ]] && out=$2; shift; done
        grep -qx "$tag" "$FAKE_RELEASES" || exit 1
        if [[ $tag == "${FAKE_FAILED:-}" ]]; then echo '{"passed":false}' > "$out"
        else echo '{"passed":true}' > "$out"; fi ;;
      "api "*)
        [[ -n ${FAKE_API_ERROR:-} ]] && { echo "gh: Bad Gateway (HTTP 502)" >&2; exit 1; }
        if [[ $* == *"/issues/"*"/comments"* ]]; then
          all="$*" q=.
          number=${all#*/issues/} number=${number%%/*}
          while [[ $# -gt 0 ]]; do [[ $1 == --jq ]] && q=$2; shift; done
          jq -r --argjson n "$number" "[.[] | select(.number == \$n) | .comments[]
            | {id: 1, body, user: (if .bot then {login: \\"madgrades-automator[bot]\\", type: \\"Bot\\"}
              else {login, type: \\"User\\"} end)}] | ($q)" "${FAKE_PRS:-/dev/null}"
          exit
        fi
        tag=${2##*/}
        grep -qx "$tag" "$FAKE_RELEASES" || { echo "HTTP 404" >&2; exit 1; }
        echo "${tag:3:10}T00:00:00Z" ;;
      "pr list")
        head="" state=open q=. app=false
        while [[ $# -gt 0 ]]; do
          case $1 in
            --head) head=$2 ;; --state) state=$2 ;; --jq) q=$2 ;;
            --author) [[ $2 == app/madgrades-automator ]] && app=true ;;
          esac
          shift
        done
        prs='[]'
        [[ -n ${FAKE_PRS:-} ]] && prs=$(cat "$FAKE_PRS")
        jq -r --arg head "$head" --arg state "$state" --argjson app "$app" \
          "[.[] | select((\$head | length) == 0 or .headRefName == \$head) | select(.state == \$state)
            | select((\$app | not) or .bot) | del(.bot)] | ($q)" \
          <<<"$prs" ;;
      "pr create") echo "https://example.invalid/pull/1" ;;
    esac
    """
)


def pr(branch, state="open", number=7, merged=False, fork=False, login="madgrades-automator",
       bot=True, comments=()):
    """A PR as gh pr list gives it. `bot` says the author is the app's bot account, which is
    what --author app/madgrades-automator matches; `comments` are (body, by the bot) pairs."""
    return {
        "headRefName": branch,
        "state": state,
        "url": f"https://example.invalid/pull/{number}",
        "number": number,
        "mergedAt": "2026-12-13T00:00:00Z" if merged else None,
        "isCrossRepository": fork,
        "author": {"login": login},
        "bot": bot,
        "comments": [{"body": body, "login": "someone", "bot": by_bot} for body, by_bot in comments],
    }


def compose(tag):
    return f"services:\n  api-v2:\n    environment:\n      MADGRADES_COURSE_DB_RELEASE: {tag}\n"


class PinCourseDbTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.origin = self.tmp / "origin.git"
        self.work = self.tmp / "work"
        bin_dir = self.tmp / "bin"
        bin_dir.mkdir()
        (bin_dir / "gh").write_text(FAKE_GH)
        (bin_dir / "gh").chmod(0o755)
        self.releases = self.tmp / "releases"
        self.log = self.tmp / "gh.log"
        self.log.write_text("")
        self.env = dict(
            os.environ,
            PATH=f"{bin_dir}:{os.environ['PATH']}",
            GH_TOKEN="test",
            FAKE_RELEASES=str(self.releases),
            FAKE_LOG=str(self.log),
            GIT_CONFIG_GLOBAL="/dev/null",
            GIT_CONFIG_NOSYSTEM="1",
        )
        self.git("init", "-q", "--bare", str(self.origin), cwd=self.tmp)
        self.git("init", "-q", "-b", "main", str(self.work), cwd=self.tmp)
        self.git("remote", "add", "origin", str(self.origin))
        self.releases.write_text(
            "\n".join(
                [
                    "db-2026-12-09-ddddddd",
                    "db-2026-12-10-aaaaaaa",
                    "db-2026-12-11-bbbbbbb",
                    "db-2026-12-12-ccccccc",
                ]
            )
            + "\n"
        )

    def tearDown(self):
        subprocess.run(["rm", "-rf", str(self.tmp)], check=True)

    def git(self, *args, cwd=None):
        return subprocess.run(
            ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
            cwd=cwd or self.work,
            env=getattr(self, "env", None),
            check=True,
            capture_output=True,
            text=True,
        ).stdout

    def commit_pin(self, tag, message, merge=False):
        """Pins `tag` on the beta's main, through a merge commit if `merge`."""
        if merge:
            self.git("switch", "-q", "-c", "side")
        (self.work / "compose.beta.yml").write_text(compose(tag))
        self.git("add", "compose.beta.yml")
        self.git("commit", "-qm", message)
        if merge:
            self.git("switch", "-q", "main")
            self.git("merge", "-q", "--no-ff", "-m", f"Merge {message}", "side")
            self.git("branch", "-q", "-D", "side")
        self.git("push", "-q", "origin", "main")

    def prs(self, *prs):
        path = self.tmp / "prs.json"
        path.write_text(json.dumps(list(prs)))
        return str(path)

    def pin(self, tag, **env):
        run = subprocess.run(
            [str(SCRIPT), tag, "beta"],
            cwd=self.work,
            env={**self.env, **env},
            capture_output=True,
            text=True,
        )
        return run.returncode, run.stdout + run.stderr

    def branch(self, tag):
        return f"auto-pin-course-db-beta-{tag}"

    def pushed(self, tag):
        return self.branch(tag) in self.git("ls-remote", "--heads", "origin")

    def test_pins_a_newer_release_and_opens_a_pr(self):
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        code, out = self.pin("db-2026-12-12-ccccccc")
        self.assertEqual(code, 0, out)
        self.assertTrue(self.pushed("db-2026-12-12-ccccccc"))
        pinned = self.git("show", f"origin/{self.branch('db-2026-12-12-ccccccc')}:compose.beta.yml")
        self.assertIn("MADGRADES_COURSE_DB_RELEASE: db-2026-12-12-ccccccc", pinned)
        self.assertIn("gh pr merge https://example.invalid/pull/1 --auto", self.log.read_text())

    def test_counts_a_pin_a_merge_commit_added(self):
        # B came in through a merge and went out by a plain commit: still a rollback.
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        self.commit_pin("db-2026-12-11-bbbbbbb", "B", merge=True)
        self.commit_pin("db-2026-12-12-ccccccc", "C")
        code, out = self.pin("db-2026-12-11-bbbbbbb")
        self.assertEqual(code, 0, out)
        self.assertIn("moved away from it", out)
        self.assertFalse(self.pushed("db-2026-12-11-bbbbbbb"))

    def test_leaves_a_pin_a_person_closed(self):
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        closed = pr(self.branch("db-2026-12-12-ccccccc"), state="closed")
        code, out = self.pin("db-2026-12-12-ccccccc", FAKE_PRS=self.prs(closed))
        self.assertEqual(code, 0, out)
        self.assertIn("a person closed the PR", out)
        self.assertFalse(self.pushed("db-2026-12-12-ccccccc"))

    def test_pins_again_after_its_own_superseded_pr(self):
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        superseded = pr(
            self.branch("db-2026-12-12-ccccccc"),
            state="closed",
            comments=[("Superseded by the pin of course-db db-2026-12-13-fffffff.", True)],
        )
        code, out = self.pin("db-2026-12-12-ccccccc", FAKE_PRS=self.prs(superseded))
        self.assertEqual(code, 0, out)
        self.assertTrue(self.pushed("db-2026-12-12-ccccccc"))

    def test_still_leaves_a_closed_pin_someone_else_called_superseded(self):
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        closed = pr(
            self.branch("db-2026-12-12-ccccccc"),
            state="closed",
            comments=[("Superseded by the pin of course-db db-2026-12-13-fffffff.", False)],
        )
        code, out = self.pin("db-2026-12-12-ccccccc", FAKE_PRS=self.prs(closed))
        self.assertEqual(code, 0, out)
        self.assertIn("a person closed", out)
        self.assertFalse(self.pushed("db-2026-12-12-ccccccc"))

    def test_ignores_prs_from_forks_and_people(self):
        # PRs named like the pin, from a fork, by a person, or by a user who took the app's
        # login: none is the pin's.
        branch = self.branch("db-2026-12-12-ccccccc")
        others = self.prs(
            pr(branch, number=66, fork=True),
            pr(branch, number=67, login="someone", bot=False),
            pr(branch, number=68, bot=False),
            pr(branch, number=69, state="closed", fork=True),
            pr(branch, number=70, state="closed", bot=False),
            pr(self.branch("db-2026-12-13-fffffff"), number=71, fork=True),
            pr(self.branch("db-2026-12-13-fffffff"), number=72, bot=False),
        )
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        code, out = self.pin("db-2026-12-12-ccccccc", FAKE_PRS=others)
        self.assertEqual(code, 0, out)
        calls = self.log.read_text()
        self.assertIn("gh pr merge https://example.invalid/pull/1 --auto", calls)
        for number in range(66, 73):
            self.assertNotIn(f"pull/{number}", calls)
        self.assertNotIn("gh pr close", calls)

    def test_shows_a_failed_request_rather_than_a_missing_release(self):
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        code, out = self.pin("db-2026-12-12-ccccccc", FAKE_API_ERROR="1")
        self.assertNotEqual(code, 0)
        self.assertIn("HTTP 502", out)
        self.assertNotIn("has no release", out)
        self.assertFalse(self.pushed("db-2026-12-12-ccccccc"))

    def test_turns_auto_merge_on_again_for_an_open_pin(self):
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        self.assertEqual(self.pin("db-2026-12-12-ccccccc")[0], 0)
        self.log.write_text("")
        self.git("switch", "-q", "--detach", "origin/main")
        code, out = self.pin(
            "db-2026-12-12-ccccccc", FAKE_PRS=self.prs(pr(self.branch("db-2026-12-12-ccccccc")))
        )
        self.assertEqual(code, 0, out)
        calls = self.log.read_text()
        self.assertNotIn("gh pr create", calls)
        self.assertIn("gh pr merge https://example.invalid/pull/7 --auto", calls)

    def test_leaves_a_release_the_pin_moved_away_from(self):
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        self.commit_pin("db-2026-12-11-bbbbbbb", "B", merge=True)
        self.commit_pin("db-2026-12-10-aaaaaaa", "Revert B")
        code, out = self.pin("db-2026-12-11-bbbbbbb")
        self.assertEqual(code, 0, out)
        self.assertIn("moved away from it", out)
        self.assertFalse(self.pushed("db-2026-12-11-bbbbbbb"))

    def test_leaves_an_older_release(self):
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        code, out = self.pin("db-2026-12-09-ddddddd")
        self.assertEqual(code, 0, out)
        self.assertIn("older than the pinned", out)
        self.assertFalse(self.pushed("db-2026-12-09-ddddddd"))

    def test_refuses_a_release_whose_gates_failed(self):
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        code, out = self.pin("db-2026-12-12-ccccccc", FAKE_FAILED="db-2026-12-12-ccccccc")
        self.assertNotEqual(code, 0)
        self.assertIn("gates didn't pass", out)
        self.assertFalse(self.pushed("db-2026-12-12-ccccccc"))

    def test_says_so_when_the_pinned_release_does_not_exist(self):
        self.commit_pin("db-2026-12-08-eeeeeee", "a pin to nothing")
        code, out = self.pin("db-2026-12-12-ccccccc")
        self.assertNotEqual(code, 0)
        self.assertIn("course-db has no release db-2026-12-08-eeeeeee; compose.beta.yml pins it", out)

    def test_opens_a_pr_for_its_own_leftover_branch(self):
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        self.assertEqual(self.pin("db-2026-12-12-ccccccc")[0], 0)
        self.log.write_text("")
        self.git("switch", "-q", "--detach", "origin/main")
        code, out = self.pin("db-2026-12-12-ccccccc")
        self.assertEqual(code, 0, out)
        self.assertIn("opening one", out)
        self.assertIn("gh pr create", self.log.read_text())

    def test_leaves_a_leftover_branch_a_person_changed(self):
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        self.git("switch", "-q", "-c", "person")
        (self.work / "compose.beta.yml").write_text(compose("db-2026-12-12-ccccccc"))
        self.git("commit", "-qam", "by hand")
        self.git("push", "-q", "origin", f"person:{self.branch('db-2026-12-12-ccccccc')}")
        code, out = self.pin("db-2026-12-12-ccccccc")
        self.assertNotEqual(code, 0)
        self.assertIn("isn't this script's pin", out)

    def test_the_bot_commit_is_what_the_leftover_check_expects(self):
        self.commit_pin("db-2026-12-10-aaaaaaa", "A")
        self.pin("db-2026-12-12-ccccccc")
        author = self.git("log", "-1", "--format=%ae", f"origin/{self.branch('db-2026-12-12-ccccccc')}")
        self.assertEqual(author.strip(), BOT)


if __name__ == "__main__":
    unittest.main()
