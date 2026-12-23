"""Exercise installation against isolated homes and a release-like bundle."""
import pathlib
import shutil
import subprocess
import tempfile
import unittest

REPO = pathlib.Path(__file__).resolve().parents[2]


class InstallTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.tmp.name)
        self.home = self.root / 'home'
        self.home.mkdir()
        self.bundle = self.root / 'release'
        self.bundle.mkdir()
        for name in ('toge', 'toged', 'toge-slint'):
            path = self.bundle / name
            path.write_text('#!/bin/sh\nexit 0\n')
            path.chmod(0o755)
        shutil.copy(REPO / 'scripts/install.sh', self.bundle / 'install.sh')
        shutil.copy(REPO / 'scripts/uninstall.sh', self.bundle / 'uninstall.sh')
        shutil.copy(REPO / 'packaging/toge.desktop', self.bundle / 'toge.desktop')
        shutil.copy(REPO / 'packaging/toge.svg', self.bundle / 'toge.svg')
        self.env = {'HOME': str(self.home), 'PATH': '/usr/bin:/bin'}
        self.prefix = self.root / 'prefix'
        self.data = self.root / 'data'
        self.config = self.root / 'config'
        self.env.update(XDG_DATA_HOME=str(self.data), XDG_CONFIG_HOME=str(self.config))

    def tearDown(self):
        self.tmp.cleanup()

    def run_script(self, name, *args):
        return subprocess.run([str(self.bundle / name), '--prefix', str(self.prefix), *args], cwd=self.bundle, env=self.env, text=True, capture_output=True, check=True)

    def test_install_bundle_autostart_and_uninstall_preserves_user_data(self):
        self.run_script('install.sh', '--no-caps', '--yes')
        for name in ('toge', 'toged', 'toge-slint'):
            self.assertTrue((self.prefix / 'bin' / name).is_file())
        self.assertTrue((self.data / 'icons/hicolor/scalable/apps/toge.svg').is_file())
        self.assertIn('Exec=' + str(self.prefix / 'bin/toge-slint'), (self.data / 'applications/toge.desktop').read_text())
        self.assertIn('--hide', (self.config / 'autostart/toge.desktop').read_text())
        (self.config / 'toge').mkdir(); (self.config / 'toge/user.toml').write_text('keep')
        (self.home / '.local/state/toge').mkdir(parents=True)
        self.run_script('uninstall.sh')
        self.assertTrue((self.config / 'toge/user.toml').exists())
        self.assertTrue((self.home / '.local/state/toge').exists())
        self.run_script('uninstall.sh', '--purge')
        self.assertFalse((self.config / 'toge').exists())
        self.assertFalse((self.home / '.local/state/toge').exists())

    def test_no_autostart(self):
        self.run_script('install.sh', '--no-caps', '--yes', '--no-autostart')
        self.assertFalse((self.config / 'autostart/toge.desktop').exists())


if __name__ == '__main__':
    unittest.main()
