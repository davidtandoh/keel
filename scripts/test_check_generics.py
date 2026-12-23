"""Tests for the generics guard. Violations are assembled so scans skip this file."""

import sys
import tempfile
import unittest
from pathlib import Path

# Bytecode embeds absolute paths, which the public-tree scan rejects.
sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

import check_generics as guard  # noqa: E402

LEGACY_NAME = "tree" + "house"


class GenericsGuard(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.policy = {**guard.load(), "debt": []}

    def write(self, text, name="src/lib.rs"):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")

    def errors(self):
        return guard.check(self.root, self.policy)[0]

    def test_current_tree_passes(self):
        self.assertEqual(guard.check(guard.ROOT, guard.load())[0], [])

    def test_clean_code_passes(self):
        self.write(
            'let a = "/home/example/work"; let b = "/Users/<name>/x"; let c = "$HOME/x";\n'
            'let d = "box.example.ts.net"; let e = format!("/home/{user}"); // *.ts.net tailed\n'
        )
        self.assertEqual(self.errors(), [])

    def test_personal_values_fail_in_every_scanned_root(self):
        values = {
            "personal home path": ["/ho" + "me/someone/work", "/Us" + "ers/someone"],
            "private tailnet name": ["box.real-net" + ".ts.net", "BOX.REAL-NET" + ".TS.NET"],
            "private tailnet id": ["tail" + "0a1b2c"],
        }
        for rule, samples in values.items():
            for sample in samples:
                for name in ("src/a.rs", "ui-src/src/a.tsx", "tests/a.rs"):
                    with self.subTest(rule=rule, name=name):
                        self.write(f"// first\nlet value = \"{sample}\";\n", name)
                        errors = self.errors()
                        self.assertEqual(len(errors), 1, errors)
                        self.assertTrue(errors[0].startswith(f"{name}:2: {rule}"), errors)
                        self.assertNotIn(sample, errors[0])
                        (self.root / name).unlink()

    def test_legacy_names_fail_in_text_and_file_names(self):
        for text in (LEGACY_NAME, "First" + "Mate", "no_" + "mistakes", "second-" + "mate"):
            with self.subTest(text=text):
                self.write(f'let tool = "{text}";\n')
                self.assertEqual(len(self.errors()), 1)
        self.write("clean\n")
        self.write("clean\n", f"tests/{LEGACY_NAME}.rs")
        self.assertEqual(len(self.errors()), 1)

    def test_debt_may_shrink_but_not_grow(self):
        self.policy["debt"] = [
            {"file": "src/lib.rs", "token": LEGACY_NAME, "count": 2, "reason": "fixture"}
        ]
        self.write(LEGACY_NAME * 3)
        self.assertEqual(len(self.errors()), 1)
        self.assertEqual(guard.shrink(self.root, self.policy), self.policy)
        self.write(LEGACY_NAME)
        errors, stale = guard.check(self.root, self.policy)
        self.assertEqual((errors, stale), ([], [("src/lib.rs", LEGACY_NAME)]))
        self.policy = guard.shrink(self.root, self.policy)
        self.assertEqual(self.policy["debt"][0]["count"], 1)
        self.write(LEGACY_NAME * 2)
        self.assertEqual(len(self.errors()), 1)
        self.write("clean\n")
        self.assertEqual(guard.shrink(self.root, self.policy)["debt"], [])


if __name__ == "__main__":
    unittest.main()
