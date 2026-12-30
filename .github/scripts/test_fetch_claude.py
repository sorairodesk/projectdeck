import base64
import hashlib
import io
import json
import re
import tarfile
import tempfile
import unittest
from pathlib import Path

import fetch_claude


def archive(body: bytes) -> bytes:
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode="w:gz") as tar:
        info = tarfile.TarInfo(fetch_claude.MEMBER)
        info.size = len(body)
        tar.addfile(info, io.BytesIO(body))
    return out.getvalue()


def integrity(data: bytes) -> str:
    return "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()


class FetchClaudeTest(unittest.TestCase):
    def test_writes_the_binary_when_the_hash_matches(self):
        data = archive(b"body")
        with tempfile.TemporaryDirectory() as dir:
            binary = fetch_claude.unpack(data, integrity(data), Path(dir))
            self.assertEqual(binary.read_bytes(), b"body")
            self.assertTrue(binary.stat().st_mode & 0o100)

    def test_refuses_another_archive(self):
        with tempfile.TemporaryDirectory() as dir:
            with self.assertRaises(ValueError):
                fetch_claude.unpack(archive(b"changed"), integrity(archive(b"body")), Path(dir))
            self.assertEqual(list(Path(dir).iterdir()), [])

    def test_the_pin_names_one_exact_version(self):
        pin = json.loads(fetch_claude.PIN.read_text(encoding="utf-8"))
        self.assertRegex(pin["version"], r"^\d+\.\d+\.\d+$")
        self.assertTrue(re.fullmatch(r"sha512-[A-Za-z0-9+/]{86}==", pin["integrity"]))
        self.assertTrue(fetch_claude.url(pin).endswith(f"-{pin['version']}.tgz"))


if __name__ == "__main__":
    unittest.main()
