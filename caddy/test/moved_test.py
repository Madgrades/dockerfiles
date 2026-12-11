#!/usr/bin/env python3
"""End-to-end tests of a site host sent to another one, as the beta is sent
to madgrades.com: Caddy's moved_site (../Caddyfile) in front of a stand-in
site (compose.yml).

    SPLIT_IMAGE=ghcr.io/madgrades/stack-tools:sha-<commit> caddy/test/moved_test.py

Standard library only; needs Docker with the Compose plugin.
"""

import os
import subprocess
import time
import unittest
import urllib.error
import urllib.request
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

HERE = Path(__file__).resolve().parent
PORT = int(os.environ.get("SPLIT_TEST_PORT", "18380"))
SITE = "beta.test"
TARGET = "https://madgrades.test"


def compose(*args: str, **env: str) -> subprocess.CompletedProcess:
    return subprocess.run(
        ["docker", "compose", *args],
        cwd=HERE,
        check=True,
        env={**os.environ, **env},
        capture_output=True,
        text=True,
    )


def start(moved_to: str) -> None:
    """(Re)starts the stack with MADGRADES_SITE_MOVED_TO at this value."""
    compose("up", "-d", "--wait", SITE_MOVED_TO=moved_to)
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        try:
            if get("/healthz").status == 200:
                return
        except OSError:
            pass
        time.sleep(0.5)
    raise RuntimeError("Caddy never answered")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


OPENER = urllib.request.build_opener(NoRedirect)


class Answer:
    def __init__(self, status: int, headers, body: str):
        self.status = status
        self.headers = headers
        self.body = body

    def cookies(self) -> dict[str, str]:
        found = {}
        for line in self.headers.get_all("Set-Cookie") or []:
            name, _, rest = line.partition("=")
            found[name] = rest.split(";")[0]
        return found

    def target(self) -> tuple[str, dict[str, list[str]]]:
        """The redirect's origin and path, and its query."""
        location = urlsplit(self.headers["Location"])
        return f"{location.scheme}://{location.netloc}{location.path}", parse_qs(location.query)


def get(path: str, cookie: str = "", host: str = SITE) -> Answer:
    headers = {"Host": host, "Accept": "text/html", "CF-Connecting-IP": "203.0.113.7"}
    if cookie:
        headers["Cookie"] = cookie
    request = urllib.request.Request(f"http://127.0.0.1:{PORT}{path}", headers=headers)
    try:
        with OPENER.open(request, timeout=10) as response:
            return Answer(response.status, response.headers, response.read().decode())
    except urllib.error.HTTPError as error:
        return Answer(error.code, error.headers, error.read().decode())


class Moved(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        start(TARGET)

    def assertMoved(self, answer: Answer, path: str, query: dict[str, list[str]]) -> None:
        self.assertEqual(answer.status, 302)
        self.assertEqual(answer.target(), (f"{TARGET}{path}", query))
        self.assertEqual(answer.headers["Cache-Control"], "no-store")
        self.assertEqual(answer.cookies(), {})

    def test_a_visitor_goes_to_the_same_page_opted_in(self):
        self.assertMoved(get("/"), "/", {"variant": ["new"], "utm_source": ["beta"]})
        self.assertMoved(
            get("/courses/gxsj/introduction-to-algorithms?instructorId=6043085&compareWith=gmup"),
            "/courses/gxsj/introduction-to-algorithms",
            {
                "instructorId": ["6043085"],
                "compareWith": ["gmup"],
                "variant": ["new"],
                "utm_source": ["beta"],
            },
        )
        self.assertMoved(
            get("/search?query=intro%20to%20cs&variant=classic"),
            "/search",
            {"query": ["intro to cs"], "variant": ["new"], "utm_source": ["beta"]},
        )

    def test_utm_parameters_are_kept(self):
        self.assertMoved(
            get("/about?utm_source=reddit&utm_medium=post"),
            "/about",
            {"utm_source": ["reddit"], "utm_medium": ["post"], "variant": ["new"]},
        )
        self.assertMoved(
            get("/about?utm_campaign=finals"),
            "/about",
            {"utm_campaign": ["finals"], "utm_source": ["beta"], "variant": ["new"]},
        )

    def test_the_check_cookie_and_the_staging_cookie_stay(self):
        for cookie in [
            "madgrades_check=abc",
            "mg_vid=1; madgrades_check=abc; x=2",
            "mg_staging=1",
            "a=b;mg_staging=1",
            "mg_staging=1; madgrades_check=abc",
        ]:
            answer = get("/about?x=1", cookie=cookie)
            self.assertEqual((answer.status, answer.body), (200, "new /about"), cookie)
        for cookie in ["madgrades_check=", "xmadgrades_check=abc", "mg_staging=0", "mg_staging=10", "xmg_staging=1"]:
            self.assertEqual(get("/about", cookie=cookie).status, 302, cookie)

    def test_staging_one_sets_the_cookie_and_zero_clears_it(self):
        on = get("/courses/abc?staging=1&x=1")
        self.assertEqual((on.status, on.headers["Location"]), (302, "/courses/abc?x=1"))
        self.assertEqual(on.cookies(), {"mg_staging": "1"})
        self.assertIn("Max-Age=31536000", on.headers["Set-Cookie"])
        self.assertEqual(on.headers["Cache-Control"], "no-store")
        self.assertEqual(get("/?staging=1").headers["Location"], "/")
        off = get("/about?staging=0", cookie="mg_staging=1")
        self.assertEqual((off.status, off.headers["Location"]), (302, "/about"))
        self.assertEqual(off.cookies(), {"mg_staging": ""})
        self.assertIn("Max-Age=0", off.headers["Set-Cookie"])

    def test_robots_and_health_answer_here(self):
        for path in ["/robots.txt", "/healthz"]:
            answer = get(path)
            self.assertEqual((answer.status, answer.body), (200, f"new {path}"))

    def test_requests_from_inside_the_container_stay(self):
        out = compose(
            "exec", "-T", "caddy", "wget", "-q", "-O", "-", "--header", f"Host: {SITE}", "http://127.0.0.1/about"
        ).stdout
        self.assertEqual(out, "new /about")

    def test_staging_pages_are_private_and_assets_keep_their_caching(self):
        page = get("/about", cookie="mg_staging=1")
        self.assertEqual(page.headers["Cache-Control"], "private, max-age=0, stale-while-revalidate=60")
        self.assertIn("Cookie", page.headers.get_all("Vary"))
        asset = get("/_astro/page.js", cookie="mg_staging=1")
        self.assertEqual(asset.headers["Cache-Control"], "public, max-age=0, s-maxage=300, stale-while-revalidate=60")

    def test_other_hosts_are_not_moved(self):
        self.assertEqual(get("/?staging=1", host="madgrades.test").cookies().get("mg_staging"), None)


class NotMoved(unittest.TestCase):
    """Without MADGRADES_SITE_MOVED_TO, as on production, nothing changes."""

    @classmethod
    def setUpClass(cls):
        start("")

    def test_every_request_is_served_as_before(self):
        for path in ["/", "/about?staging=1", "/healthz"]:
            answer = get(path)
            self.assertEqual((answer.status, answer.body), (200, f"new {path.split('?')[0]}"))
            self.assertEqual(answer.cookies(), {})
            self.assertEqual(answer.headers["Cache-Control"], "public, max-age=0, s-maxage=300, stale-while-revalidate=60")


if __name__ == "__main__":
    try:
        unittest.main(verbosity=2)
    finally:
        compose("down", "--remove-orphans")
