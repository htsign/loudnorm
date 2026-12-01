import subprocess
import sys
import unittest
from pathlib import Path

from backport_version import next_version


class NextVersionTest(unittest.TestCase):
    def test_takes_main_version_when_develop_has_not_moved_from_base(self):
        cases = [
            ("one hotfix", "0.5.0", "0.5.0", "0.5.1", "0.5.1"),
            ("no hotfix", "0.5.0", "0.5.0", "0.5.0", "0.5.0"),
        ]

        for name, base, develop, main, expected in cases:
            with self.subTest(name, base=base, develop=develop, main=main):
                self.assertEqual(next_version(base, develop, main), expected)

    def test_raises_develop_patch_by_hotfix_count_when_develop_has_moved_from_base(self):
        cases = [
            ("develop ahead of main", "0.5.0", "0.5.2", "0.5.1", "0.5.3"),
            ("develop equal to main", "0.5.0", "0.5.1", "0.5.1", "0.5.2"),
            ("two hotfixes", "0.5.0", "0.5.1", "0.5.2", "0.5.3"),
            ("minor bump on develop", "0.5.0", "0.6.0", "0.5.1", "0.6.1"),
            ("major bump on develop", "0.5.0", "1.0.0", "0.5.1", "1.0.1"),
            ("no hotfix", "0.5.1", "0.5.3", "0.5.1", "0.5.3"),
            ("minor bump on develop after an earlier backport", "0.5.3", "0.6.0", "0.5.4", "0.6.1"),
            ("carry into two digits", "0.5.9", "0.5.11", "0.5.10", "0.5.12"),
        ]

        for name, base, develop, main, expected in cases:
            with self.subTest(name, base=base, develop=develop, main=main):
                self.assertEqual(next_version(base, develop, main), expected)

    def test_rejects_versions_that_break_the_hotfix_rules(self):
        cases = [
            ("main changes minor", "0.5.0", "0.5.2", "0.6.0"),
            ("main changes major", "0.5.0", "0.5.2", "1.0.0"),
            ("main below base", "0.5.1", "0.5.1", "0.5.0"),
            ("develop below base", "0.5.1", "0.5.0", "0.5.1"),
            ("develop below base, two digits", "0.5.10", "0.5.9", "0.5.10"),
        ]

        for name, base, develop, main in cases:
            with self.subTest(name, base=base, develop=develop, main=main):
                with self.assertRaises(ValueError):
                    next_version(base, develop, main)

    def test_rejects_a_version_not_in_x_y_z_form_in_any_position(self):
        malformed = ["0.5.1-rc.1", "0.5.1+abc", "0.5", "0.5.1.0", "v0.5.1", "01.5.0", "", "0.05.0", "0.5.01", " 0.5.1", "0.5.1\n"]
        positions = ["base", "develop", "main"]
        for version in malformed:
            for position in positions:
                args = {"base": "0.5.0", "develop": "0.5.0", "main": "0.5.0", position: version}
                with self.subTest(version=version, position=position):
                    with self.assertRaises(ValueError):
                        next_version(**args)


SCRIPT = Path(__file__).with_name("backport_version.py")


def run_cli(*args):
    return subprocess.run(
        [sys.executable, str(SCRIPT), *args], capture_output=True, text=True, timeout=60
    )


class CliTest(unittest.TestCase):
    def test_prints_the_next_version_and_exits_with_zero(self):
        result = run_cli("0.5.0", "0.5.2", "0.5.1")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, "0.5.3\n")

    def test_exits_with_non_zero_and_a_message_on_stderr_for_an_invalid_version(self):
        cases = [
            ("main changes minor", ["0.5.0", "0.5.2", "0.6.0"]),
            ("develop not in X.Y.Z form", ["0.5.0", "v0.5.2", "0.5.1"]),
        ]
        for name, args in cases:
            with self.subTest(name, args=args):
                result = run_cli(*args)

                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                self.assertNotEqual(result.stderr, "")

    def test_exits_with_non_zero_when_not_given_exactly_three_arguments(self):
        cases = [
            ("no arguments", []),
            ("two arguments", ["0.5.0", "0.5.2"]),
            ("four arguments", ["0.5.0", "0.5.2", "0.5.1", "0.5.1"]),
        ]
        for name, args in cases:
            with self.subTest(name, args=args):
                result = run_cli(*args)

                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(result.stdout, "")
                self.assertIn("Usage", result.stderr)


if __name__ == "__main__":
    unittest.main()
