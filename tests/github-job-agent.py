"""Check the job agent's input validation and the environment it hands to Nix."""

import importlib.util
import os
import tempfile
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

    def test_mldsa44_ed25519_keys_are_accepted(self):
        key = "ssh-mldsa44-ed25519 AAAAE3NzaC1tbGRzYTQ0LWVkMjU1MTkAAAVA" + "A" * 1700
        self.assertTrue(module.valid_public_keys(key + " pq@host"))
        self.assertTrue(module.valid_public_keys("restrict " + key))
        self.assertFalse(module.valid_public_keys("ssh-mldsa44 AAAA"))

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


class SshdTest(unittest.TestCase):
    def test_lease_images_use_their_own_sshd(self):
        with mock.patch.object(module, "LEASE_IMAGE", True), \
                mock.patch.object(module, "nix_openssh") as nix_openssh:
            self.assertEqual(module.openssh_tool("ssh"), "ssh")
            command = module.sshd_command("/tmp/config")
        nix_openssh.assert_not_called()
        self.assertEqual(command[-5:], ["/usr/sbin/sshd", "-D", "-e", "-f", "/tmp/config"])

    def test_hosted_runners_use_the_nix_sshd(self):
        # Ubuntu's OpenSSH 9.6 cannot verify ssh-mldsa44-ed25519 keys.
        with mock.patch.object(module, "LEASE_IMAGE", False), \
                mock.patch.object(module, "nix_openssh", return_value=Path("/nix/store/x-openssh")):
            self.assertEqual(module.openssh_tool("ssh-keygen"), "/nix/store/x-openssh/bin/ssh-keygen")
            command = module.sshd_command("/tmp/config")
        self.assertIn("/nix/store/x-openssh/bin/sshd", command)
        self.assertNotIn("/usr/sbin/sshd", command)
        self.assertIn("--stack=67108864:67108864", command)

    def test_sshd_does_not_use_pam(self):
        with tempfile.TemporaryDirectory() as directory, \
                mock.patch.object(module.subprocess, "run"), \
                mock.patch.object(module, "build_user_home", return_value=Path("/home/rworker")):
            config, _ = module.prepare_sshd(Path(directory), KEY)
            self.assertIn("UsePAM no\n", config.read_text())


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
