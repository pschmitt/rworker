"""Check the job agent's input validation and the environment it hands to Nix."""

import importlib.util
import os
import unittest
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).resolve().parent.parent / "scripts" / "github-job-agent.py"
spec = importlib.util.spec_from_file_location("github_job_agent", SCRIPT)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)

KEY = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIEexample"


class PublicKeyTest(unittest.TestCase):
    def test_plain_keys_are_accepted(self):
        self.assertTrue(module.valid_public_keys(KEY))
        self.assertTrue(module.valid_public_keys(KEY + " user@host"))
        self.assertTrue(module.valid_public_keys(KEY + "\n" + KEY + " second"))
        self.assertTrue(module.valid_public_keys("ssh-rsa AAAAB3NzaC1yc2E= c"))

    def test_the_controllers_restricted_keys_are_accepted(self):
        # The console and operator keys the controller appends to a lease.
        restricted = (
            "no-agent-forwarding,no-port-forwarding,no-X11-forwarding,no-user-rc " + KEY
        )
        self.assertTrue(module.valid_public_keys(KEY + "\n" + restricted))
        self.assertTrue(module.valid_public_keys("restrict " + KEY + " c"))

    def test_options_and_extra_lines_are_refused(self):
        for text in (
            'command="id" ' + KEY,
            'no-pty,command="id" ' + KEY,
            KEY + "\n",
            KEY + "\n\n" + KEY,
            KEY + "\r\ncommand=\"id\" " + KEY,
            KEY + ' c"\ncommand="x" ' + KEY,
            'no-pty,environment="X=1" ' + KEY,
            "no-pty," + KEY,
            "permitopen " + KEY,
            "ssh-dss AAAAB3NzaC1kc3M=",
            "",
            None,
            ["ssh-ed25519 AAAA"],
        ):
            with self.subTest(text=text):
                self.assertFalse(module.valid_public_keys(text))

    def test_prepare_sshd_stops_before_writing(self):
        with mock.patch.object(module.subprocess, "run") as run:
            with self.assertRaises(ValueError):
                module.prepare_sshd(Path("/nonexistent"), 'command="id" ' + KEY)
            run.assert_not_called()


class DaemonEnvironmentTest(unittest.TestCase):
    def test_the_daemon_does_not_inherit_secrets(self):
        secrets = {
            "RWORKER_GATEWAY_KEY": "key",
            "ACTIONS_ID_TOKEN_REQUEST_TOKEN": "token",
            "RWORKER_GITLAB_ID_TOKEN": "jwt",
        }
        with mock.patch.dict(os.environ, {**secrets, "PATH": "/bin"}):
            environment = module.daemon_environment("/home/rworker/aws")
        self.assertEqual(environment["PATH"], "/bin")
        self.assertEqual(environment["AWS_SHARED_CREDENTIALS_FILE"], "/home/rworker/aws")
        self.assertFalse(environment.keys() & secrets.keys())


if __name__ == "__main__":
    unittest.main()
