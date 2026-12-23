"""Verify source checks and export checks use their intended roots."""

import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


SCRIPT = Path(__file__).with_name("check_markdown_links.py")
SPEC = importlib.util.spec_from_file_location("check_markdown_links", SCRIPT)
links = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(links)


class RootTests(unittest.TestCase):
    def test_source_check_is_independent_of_working_directory(self):
        with tempfile.TemporaryDirectory() as directory:
            with (
                patch("sys.argv", [str(SCRIPT)]),
                patch.object(Path, "cwd", return_value=Path(directory)),
                patch.object(links, "check", return_value=0) as check,
            ):
                self.assertEqual(links.main(), 0)
                check.assert_called_once_with(SCRIPT.resolve().parents[1], False)

    def test_standalone_checks_requested_export_directory(self):
        with tempfile.TemporaryDirectory() as directory:
            with (
                patch("sys.argv", [str(SCRIPT), "--standalone"]),
                patch.object(Path, "cwd", return_value=Path(directory)),
                patch.object(links, "check", return_value=0) as check,
            ):
                self.assertEqual(links.main(), 0)
                check.assert_called_once_with(Path(directory), True)

    def test_explicit_root_overrides_default(self):
        with tempfile.TemporaryDirectory() as directory:
            with (
                patch("sys.argv", [str(SCRIPT), "--root", directory]),
                patch.object(links, "check", return_value=0) as check,
            ):
                self.assertEqual(links.main(), 0)
                check.assert_called_once_with(Path(directory).resolve(), False)


if __name__ == "__main__":
    unittest.main()
