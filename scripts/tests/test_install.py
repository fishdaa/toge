"""Exercise installation against isolated homes and a release-like bundle."""
import os
import pathlib
import pty
import select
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
        for name in ('toge', 'toged', 'toge-ui'):
            path = self.bundle / name
            path.write_text(f'#!/bin/sh\necho {name} fixture\n')
            path.chmod(0o755)
        shutil.copy(REPO / 'scripts/install.sh', self.bundle / 'install.sh')
        shutil.copy(REPO / 'scripts/uninstall.sh', self.bundle / 'uninstall.sh')
        shutil.copy(REPO / 'packaging/toge.desktop', self.bundle / 'toge.desktop')
        shutil.copy(REPO / 'packaging/toge.svg', self.bundle / 'toge.svg')
        shutil.copytree(REPO / 'packaging/completions', self.bundle / 'completions')
        shutil.copytree(REPO / 'packaging/man', self.bundle / 'man')
        shutil.copytree(REPO / 'packaging/integration', self.bundle / 'integration')
        self.env = {'HOME': str(self.home), 'PATH': '/usr/bin:/bin'}
        self.prefix = self.root / 'prefix'
        self.data = self.root / 'data'
        self.config = self.root / 'config'
        self.env.update(XDG_DATA_HOME=str(self.data), XDG_CONFIG_HOME=str(self.config))

    def tearDown(self):
        self.tmp.cleanup()

    def run_script(self, name, *args, env=None):
        return subprocess.run(
            [str(self.bundle / name), '--prefix', str(self.prefix), *args],
            cwd=self.bundle,
            env=env or self.env,
            text=True,
            capture_output=True,
            check=True,
        )

    def test_install_bundle_autostart_and_uninstall_preserves_user_data(self):
        self.run_script('install.sh', '--no-caps', '--yes')
        for name in ('toge', 'toged', 'toge-ui'):
            self.assertTrue((self.prefix / 'bin' / name).is_file())
        self.assert_client_runs_under_both_names()
        self.assertTrue((self.data / 'icons/hicolor/scalable/apps/toge.svg').is_file())
        self.assertIn(
            'Exec=' + str(self.prefix / 'bin/toge-ui'),
            (self.data / 'applications/toge.desktop').read_text(),
        )
        self.assertIn(
            'Exec=' + str(self.prefix / 'bin/toge-ui') + ' --background',
            (self.config / 'autostart/toge.desktop').read_text(),
        )
        cfg_text = (self.config / 'toge/config.toml').read_text()
        self.assertIn('[index]\nsize = false\n', cfg_text)
        self.assertIn(f'[roots]\nauto_detect = false\ninclude = ["{self.home}"]\n', cfg_text)

        (self.config / 'toge/user.toml').write_text('keep')
        (self.home / '.local/state/toge').mkdir(parents=True)
        self.run_script('uninstall.sh')
        self.assertTrue((self.config / 'toge/user.toml').exists())
        self.assertTrue((self.home / '.local/state/toge').exists())
        self.run_script('uninstall.sh', '--purge')
        self.assertFalse((self.config / 'toge').exists())
        self.assertFalse((self.home / '.local/state/toge').exists())
        self.assertEqual(list((self.prefix / 'bin').iterdir()), [])

    def assert_client_runs_under_both_names(self):
        client, link = self.prefix / 'bin/toge-ui', self.prefix / 'bin/toge-slint'
        self.assertFalse(client.is_symlink())
        self.assertTrue(link.is_symlink())
        self.assertEqual(os.readlink(link), 'toge-ui')
        for path in (client, link):
            result = subprocess.run([str(path), '--version'], capture_output=True, text=True, check=True)
            self.assertEqual(result.stdout, 'toge-ui fixture\n')

    def test_upgrade_replaces_the_former_binary_with_a_link(self):
        (self.prefix / 'bin').mkdir(parents=True)
        old = self.prefix / 'bin/toge-slint'
        old.write_text('#!/bin/sh\necho old\n')
        old.chmod(0o755)
        self.run_script('install.sh', '--yes')
        self.assert_client_runs_under_both_names()
        self.run_script('install.sh', '--yes')
        self.assert_client_runs_under_both_names()

    def test_installs_older_bundle_with_the_former_binary_name(self):
        (self.bundle / 'toge-ui').rename(self.bundle / 'toge-slint')
        self.run_script('install.sh', '--yes')
        self.assert_client_runs_under_both_names()

    def completion_files(self):
        return [
            self.data / 'bash-completion/completions/toge',
            self.data / 'zsh/site-functions/_toge',
            self.data / 'fish/vendor_completions.d/toge.fish',
        ]

    def test_completions_and_man_page_are_installed_and_removed(self):
        self.run_script('install.sh', '--yes')
        man_page = self.prefix / 'share/man/man1/toge.1'
        for path in [*self.completion_files(), man_page]:
            self.assertTrue(path.is_file(), path)
        other = self.data / 'zsh/site-functions/_other'
        other.write_text('keep')
        self.run_script('uninstall.sh')
        for path in [*self.completion_files(), man_page]:
            self.assertFalse(path.exists(), path)
        self.assertTrue(other.exists())

    def test_completions_and_man_page_can_be_skipped(self):
        man_page = self.prefix / 'share/man/man1/toge.1'
        self.run_script('install.sh', '--yes', '--no-completions', '--no-man')
        for path in [*self.completion_files(), man_page]:
            self.assertFalse(path.exists(), path)
        self.run_script('install.sh', '--yes', '--no-completions')
        self.assertTrue(man_page.is_file())
        self.assertFalse(self.completion_files()[0].exists())

    def test_installs_older_bundle_without_completions_or_man_page(self):
        shutil.rmtree(self.bundle / 'completions')
        shutil.rmtree(self.bundle / 'man')
        self.run_script('install.sh', '--yes')
        self.assertTrue((self.prefix / 'bin/toge').is_file())
        self.assertFalse(self.completion_files()[0].exists())

    def integration_files(self):
        """Service, Dolphin menu, KRunner plugin and GNOME search provider."""
        return [
            self.data / 'dbus-1/services/io.github.fishdaa.Toge.SearchProvider.service',
            self.data / 'kio/servicemenus/toge-search.desktop',
            self.data / 'krunner/dbusplugins/toge-krunner.desktop',
            self.prefix / 'share/gnome-shell/search-providers/io.github.fishdaa.Toge.search-provider.ini',
        ]

    def test_desktop_integration_is_installed_and_removed(self):
        for prefix in ('prefix', 'my \\ prefix'):
            with self.subTest(prefix=prefix):
                self.prefix = self.root / prefix
                self.run_script('install.sh', '--yes', '--no-caps')
                service, menu, runner, gnome = self.integration_files()
                command = str(self.prefix / 'bin/toge-ui').replace('\\', '\\\\')
                command = f'Exec="{command}"' if ' ' in command else f'Exec={command}'
                self.assertIn(f'{command} --search-provider\n', service.read_text())
                self.assertIn(f'{command} --in-folder %f\n', menu.read_text())
                for path in (service, menu):
                    self.assertEqual(path.read_text().count('Exec='), 1)
                    self.assertEqual(
                        os.stat(path).st_mode & 0o777, 0o755 if path == menu else 0o644
                    )
                    self.assertEqual([p.name for p in path.parent.iterdir()], [path.name])
                self.assertTrue(runner.is_file())
                self.assertTrue(gnome.is_file())
                self.run_script('uninstall.sh')
                for path in self.integration_files():
                    self.assertFalse(path.exists(), path)

    def test_installs_older_bundle_without_desktop_integration(self):
        shutil.rmtree(self.bundle / 'integration')
        self.run_script('install.sh', '--yes')
        self.assertTrue((self.prefix / 'bin/toge').is_file())
        for path in self.integration_files():
            self.assertFalse(path.exists(), path)

    def test_gnome_users_are_told_about_the_system_folder(self):
        fake_bin = self.root / 'fake-bin'
        fake_bin.mkdir()
        (fake_bin / 'gnome-shell').write_text('#!/bin/sh\n')
        (fake_bin / 'gnome-shell').chmod(0o755)
        env = dict(self.env, PATH=f'{fake_bin}:/usr/bin:/bin')
        hint = '/usr/local/share/gnome-shell/search-providers'
        self.assertIn(hint, self.run_script('install.sh', '--yes', env=env).stdout)

    def test_no_autostart(self):
        self.run_script('install.sh', '--no-caps', '--yes', '--no-autostart')
        self.assertFalse((self.config / 'autostart/toge.desktop').exists())

    def test_roots_and_index_size_write_config_and_preserve_existing(self):
        self.run_script(
            'install.sh',
            '--roots',
            '/srv/media, /opt/docs',
            '--index-size',
            '--yes',
        )
        cfg = self.config / 'toge/config.toml'
        cfg_text = cfg.read_text()
        self.assertIn('[index]\nsize = true\n', cfg_text)
        self.assertIn('include = ["/srv/media", "/opt/docs"]\n', cfg_text)

        # Re-running with --yes and no explicit config flags preserves existing config.toml.
        cfg.write_text('# custom user config\n[index]\nsize = false\n')
        self.run_script('install.sh', '--yes')
        self.assertEqual(cfg.read_text(), '# custom user config\n[index]\nsize = false\n')

        # Explicitly passing --roots updates config.toml.
        self.run_script('install.sh', '--roots', '/data', '--yes')
        updated = cfg.read_text()
        self.assertIn('[index]\nsize = false\n', updated)
        self.assertIn('include = ["/data"]\n', updated)

    def test_watcher_inotify_skips_setcap_and_fanotify_invokes_it(self):
        fake_bin = self.root / 'fake-bin'
        fake_bin.mkdir()
        marker = self.root / 'cap-calls.log'
        for tool in ('setcap', 'sudo', 'pkexec'):
            shim = fake_bin / tool
            shim.write_text(
                f'#!/bin/sh\necho "{tool} $*" >> "{marker}"\nexit 0\n'
            )
            shim.chmod(0o755)
        env = dict(self.env, PATH=f'{fake_bin}:/usr/bin:/bin')

        # Default and explicit --watcher inotify must not invoke setcap/sudo/pkexec.
        self.run_script('install.sh', '--watcher', 'inotify', '--yes', env=env)
        self.assertFalse(marker.exists(), 'inotify mode must skip setcap/sudo/pkexec')

        # Explicit --watcher fanotify without --no-caps invokes sudo setcap under --yes.
        self.run_script('install.sh', '--watcher', 'fanotify', '--yes', env=env)
        self.assertTrue(marker.exists(), 'fanotify mode should attempt capability grant')
        self.assertIn('setcap cap_sys_admin,cap_dac_read_search+ep', marker.read_text())

    def test_interactive_setup_prompts_and_writes_config(self):
        master_fd, slave_fd = pty.openpty()
        proc = subprocess.Popen(
            [str(self.bundle / 'install.sh'), '--prefix', str(self.prefix), '--no-caps'],
            cwd=self.bundle,
            env=self.env,
            stdin=slave_fd,
            stdout=slave_fd,
            stderr=slave_fd,
            close_fds=True,
        )
        os.close(slave_fd)
        try:
            answers = b'/tmp/projects,/tmp/notes\n1\nn\ny\n'
            os.write(master_fd, answers)
            chunks = []
            while True:
                rlist, _, _ = select.select([master_fd], [], [], 5.0)
                if not rlist:
                    break
                try:
                    data = os.read(master_fd, 4096)
                except OSError:
                    break
                if not data:
                    break
                chunks.append(data)
            rc = proc.wait(timeout=5)
        finally:
            os.close(master_fd)

        output = b''.join(chunks).decode('utf-8', errors='replace')
        self.assertEqual(rc, 0, f'interactive install failed:\n{output}')
        self.assertFalse((self.config / 'autostart/toge.desktop').exists())
        cfg_text = (self.config / 'toge/config.toml').read_text()
        self.assertIn('[index]\nsize = true\n', cfg_text)
        self.assertIn('include = ["/tmp/projects", "/tmp/notes"]\n', cfg_text)


if __name__ == '__main__':
    unittest.main()

    def test_index_size_merges_without_truncating_existing_config(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bundle = self._make_bundle(root)
            prefix = root / "prefix with space"
            env = {
                **os.environ,
                "HOME": str(root / "home"),
                "XDG_DATA_HOME": str(root / "data"),
                "XDG_CONFIG_HOME": str(root / "config"),
            }
            cfg = root / "config" / "toge" / "config.toml"
            cfg.parent.mkdir(parents=True, exist_ok=True)
            cfg.write_text(
                '[index]\nsize = false\n\n[roots]\nauto_detect = false\ninclude = ["/keep/me"]\n\n[exclude]\nfolders = ["node_modules"]\n'
            )
            autostart = root / "config" / "autostart" / "toge.desktop"
            autostart.parent.mkdir(parents=True, exist_ok=True)
            autostart.write_text("[Desktop Entry]\nName=Toge\n")

            subprocess.run(
                [
                    "sh",
                    str(bundle / "install.sh"),
                    "--prefix",
                    str(prefix),
                    "--index-size",
                    "--no-autostart",
                    "--no-caps",
                    "--yes",
                ],
                env=env,
                check=True,
                capture_output=True,
                text=True,
            )

            updated = cfg.read_text()
            self.assertIn("size = true", updated)
            self.assertIn('include = ["/keep/me"]', updated)
            self.assertIn('folders = ["node_modules"]', updated)
            self.assertFalse(autostart.exists())
            desktop = (root / "data" / "applications" / "toge.desktop").read_text()
            self.assertIn(f'Exec="{prefix}/bin/toge-ui"', desktop)
