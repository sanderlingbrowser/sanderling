import sys
import unittest

from agent_cost import run


class TestAgentCost(unittest.TestCase):
    def check(self, code, timeout=2):
        return run([sys.executable, "-c", code], ["Ready"], timeout)

    def test_success(self):
        row = self.check("import time; print('Ready'); time.sleep(.12)")
        self.assertTrue(row["ok"])
        self.assertGreater(row["peak_pss_kib"], 0)
        self.assertGreater(row["cpu_s"], 0)

    def test_missing(self):
        self.assertEqual(self.check("print('partial')")["missing"], ["Ready"])

    def test_hidden(self):
        self.assertFalse(self.check("print('Ready HiddenMarker')")["ok"])

    def test_exit_code(self):
        self.assertFalse(self.check("import sys; print('Ready'); sys.exit(1)")["ok"])

    def test_timeout(self):
        self.assertTrue(self.check("import time; time.sleep(10)", .1)["timeout"])


if __name__ == "__main__":
    unittest.main()
