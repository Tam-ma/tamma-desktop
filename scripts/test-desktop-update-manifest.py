import runpy
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory

generator = runpy.run_path(str(Path(__file__).with_name("desktop-update-manifest.py")))


class ManifestTest(unittest.TestCase):
    def test_all_platforms_and_incomplete_release(self):
        with TemporaryDirectory() as tmp:
            directory = Path(tmp)
            for asset in generator["ASSETS"].values():
                (directory / asset).write_bytes(b"bundle")
                (directory / (asset + ".sig")).write_text("signature\n")

            def generate():
                return generator["manifest"](directory, "v1.0.0", "1.0.0", "Notes")

            feed = generate()
            self.assertEqual(set(feed["platforms"]), {"darwin-aarch64", "darwin-x86_64", "windows-x86_64", "linux-x86_64"})
            for target in feed["platforms"].values():
                self.assertEqual(target["signature"], "signature")
                self.assertTrue(target["url"].startswith("https://github.com/Tam-ma/tamma-desktop/releases/download/v1.0.0/"))
            (directory / (asset + ".sig")).write_text(" ")
            with self.assertRaises(ValueError):
                generate()
            (directory / asset).unlink()
            with self.assertRaises(FileNotFoundError):
                generate()


if __name__ == "__main__":
    unittest.main()
