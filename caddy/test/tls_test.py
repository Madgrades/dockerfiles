#!/usr/bin/env python3
"""End-to-end tests of HTTPS from the CDN: Caddy (../Caddyfile) with and
without ../../compose.tls.yml, in front of stand-ins (compose.yml), with a
throwaway CA.

    SPLIT_IMAGE=ghcr.io/madgrades/stack-tools:sha-<commit> caddy/test/tls_test.py

Standard library only; needs openssl, and Docker with the Compose plugin.
"""

import http.client
import os
import socket
import ssl
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
HTTP_PORT = int(os.environ.get("SPLIT_TEST_PORT", "18380"))
HTTPS_PORT = int(os.environ.get("SPLIT_TEST_HTTPS_PORT", "18443"))
HOSTS = ["api.test", "beta.test", "madgrades.test", "www.test"]
TLS_DIR = tempfile.TemporaryDirectory()


def compose(*args: str, tls: bool, **env: str) -> subprocess.CompletedProcess:
    files = ["-f", "compose.yml", *(["-f", "../../compose.tls.yml"] if tls else [])]
    return subprocess.run(
        ["docker", "compose", *files, *args],
        cwd=HERE,
        env={
            **os.environ,
            "SITE_MOVED_TO": "",
            "ROLLOUT_NEW_PERCENT": "100",
            "MADGRADES_API_HOST": "api.test",
            "MADGRADES_SITE_HOST": "beta.test",
            "MADGRADES_SPLIT_HOST": "madgrades.test",
            "MADGRADES_REDIRECT_HOST": "www.test",
            "MADGRADES_REDIRECT_TO": "https://madgrades.test",
            "MADGRADES_HTTPS_PORT": f"127.0.0.1:{HTTPS_PORT}",
            "MADGRADES_TLS_DIR": TLS_DIR.name,
            **env,
        },
        check=True,
        capture_output=True,
        text=True,
    )


def start(tls: bool, **env: str) -> None:
    compose("up", "-d", "--wait", tls=tls, **env)
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        try:
            get("other.test")
            return
        except OSError:
            time.sleep(0.5)
    raise RuntimeError("Caddy never answered")


def openssl(*args: str) -> None:
    subprocess.run(["openssl", *args], cwd=TLS_DIR.name, check=True, capture_output=True)


def make_certificate() -> None:
    """The steps in README.md, with a throwaway CA in the CDN's place."""
    openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-subj", "/CN=Test CA", "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-keyout", "origin.key", "-out", "origin.csr", "-subj", "/CN=test")
    names = ",".join(f"DNS:{h}" for h in HOSTS)
    Path(TLS_DIR.name, "san").write_text(f"subjectAltName={names}\nauthorityKeyIdentifier=keyid\n")
    openssl("x509", "-req", "-in", "origin.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-out", "origin.pem", "-extfile", "san")


class SniConnection(http.client.HTTPSConnection):
    """Connects to this machine, but asks for and verifies `name`, as the
    CDN does in its strict mode."""

    def __init__(self, name: str):
        context = ssl.create_default_context(cafile=f"{TLS_DIR.name}/ca.pem")
        # Newer Pythons' default; on older ones too, so both check the same.
        context.verify_flags |= ssl.VERIFY_X509_STRICT
        super().__init__("127.0.0.1", HTTPS_PORT, timeout=10, context=context)
        self.name, self.context = name, context

    def connect(self) -> None:
        raw = socket.create_connection((self.host, self.port), self.timeout)
        self.sock = self.context.wrap_socket(raw, server_hostname=self.name)


def get(host: str, path: str = "/", tls: bool = False, sni: str = "") -> tuple[int, str, str]:
    """The status, body and Location."""
    connection = SniConnection(sni or host) if tls else http.client.HTTPConnection("127.0.0.1", HTTP_PORT, timeout=10)
    try:
        connection.request(
            "GET", path, headers={"Host": host, "CF-Connecting-IP": "203.0.113.7", "X-Forwarded-Proto": "https"}
        )
        answer = connection.getresponse()
        return answer.status, answer.read().decode(), answer.headers.get("Location", "")
    finally:
        connection.close()


class Same:
    """What every way in answers."""

    schemes = [False]

    def test_each_host_is_served(self):
        for tls in self.schemes:
            with self.subTest(tls=tls):
                self.assertEqual(get("api.test", "/x", tls)[:2], (200, "api /x"))
                self.assertEqual(get("beta.test", "/x", tls)[:2], (200, "new /x"))
                self.assertEqual(get("madgrades.test", "/courses/x", tls)[:2], (200, "new /courses/x"))

    def test_the_redirect_host_keeps_the_path(self):
        for tls in self.schemes:
            with self.subTest(tls=tls):
                status, _, location = get("www.test", "/a?b=1", tls)
                self.assertEqual((status, location), (301, "https://madgrades.test/a?b=1"))

    def test_an_unknown_host_gets_421(self):
        for tls in self.schemes:
            with self.subTest(tls=tls):
                self.assertEqual(get("other.test", "/", tls, sni="api.test")[0], 421)


class Off(Same, unittest.TestCase):
    """Without the layer: HTTP alone, as before."""

    @classmethod
    def setUpClass(cls):
        start(tls=False, MADGRADES_TLS_DIR="/nonexistent")

    def test_nothing_listens_for_https(self):
        with self.assertRaises(OSError):
            get("api.test", "/", tls=True)
        listening = compose("exec", "-T", "caddy", "netstat", "-ltn", tls=False).stdout
        self.assertIn(":80 ", listening)
        self.assertNotIn(":443 ", listening)


class On(Same, unittest.TestCase):
    """With the layer: HTTPS, verified against the CA, beside HTTP."""

    schemes = [False, True]

    @classmethod
    def setUpClass(cls):
        start(tls=True)

    def test_a_name_without_a_certificate_is_refused(self):
        with self.assertRaises(ssl.SSLError) as refused:
            get("other.test", "/", tls=True)
        # By Caddy, not by this test's own check of the certificate.
        self.assertNotIsInstance(refused.exception, ssl.SSLCertVerificationError)


class Stranger(unittest.TestCase):
    """With the layer, a peer outside the CDN's ranges."""

    @classmethod
    def setUpClass(cls):
        start(tls=True, EDGE_PEERS="192.0.2.0/24")

    def test_every_served_host_answers_403(self):
        for tls in [False, True]:
            for host in ["api.test", "beta.test", "madgrades.test"]:
                with self.subTest(tls=tls, host=host):
                    self.assertEqual(get(host, "/", tls)[0], 403)


if __name__ == "__main__":
    try:
        make_certificate()
        unittest.main(verbosity=2)
    finally:
        compose("down", "--volumes", "--remove-orphans", tls=True)
        TLS_DIR.cleanup()
