"""Check packaging metadata, completions, workflows, and shell syntax.

Tests that need a tool missing from this machine are skipped; CI's `packaging`
job installs all of them.
"""

import os
import pathlib
import re
import shutil
import subprocess
import tempfile
import unittest
from unittest import mock

try:
    import yaml
except ImportError:
    yaml = None


REPO = pathlib.Path(__file__).resolve().parents[2]
PACKAGING = REPO / "packaging"
COMPLETIONS = PACKAGING / "completions"
INSTALLED = {
    "usr/bin/toge",
    "usr/bin/toged",
    "usr/bin/toge-ui",
    "usr/bin/toge-slint",
    "usr/share/applications/toge.desktop",
    "usr/share/icons/hicolor/scalable/apps/toge.svg",
    "usr/share/bash-completion/completions/toge",
    "usr/share/zsh/site-functions/_toge",
    "usr/share/fish/vendor_completions.d/toge.fish",
    "usr/share/man/man1/toge.1",
}


def needs(*tools):
    missing = [tool for tool in tools if shutil.which(tool) is None]
    return unittest.skipIf(missing, f"missing {', '.join(missing)}")


class CommandError(subprocess.CalledProcessError):
    def __str__(self):
        return f"{super().__str__()}\nstdout:\n{self.stdout}\nstderr:\n{self.stderr}"


def run(*args, **kwargs):
    result = subprocess.run(
        [str(arg) for arg in args], capture_output=True, text=True, **kwargs
    )
    if result.returncode != 0:
        raise CommandError(
            result.returncode, [str(arg) for arg in args], result.stdout, result.stderr
        )
    return result


def workspace_version():
    manifest = (REPO / "Cargo.toml").read_text()
    return re.search(r'\[workspace\.package\][\s\S]*?^version = "([^"]+)"', manifest, re.M).group(1)


def parsed_flags():
    """Every flag name matched by `NdlOptions::parse`."""
    opts = (REPO / "toge-core/src/opts.rs").read_text()
    parser = opts[opts.index("let flag = arg.trim_start_matches('-');"):]
    parser = parser[: parser.index("_ => return Err")]
    flags = set()
    for arm in re.findall(r'^\s*((?:"[^"]+"\s*\|\s*)*"[^"]+")\s*=>', parser, re.M):
        flags.update(re.findall(r'"([^"]+)"', arm))
    return flags


def bash_completions(*words):
    script = (
        'source "$1"; shift; COMP_WORDS=("$@"); COMP_CWORD=$(($# - 1)); '
        "compopt() { :; }; _toge; printf '%s\\n' \"${COMPREPLY[@]}\""
    )
    return run("bash", "-c", script, "bash", COMPLETIONS / "toge.bash", *words).stdout.split()


class CompletionsTest(unittest.TestCase):
    def test_bash_completes_every_long_flag_in_both_forms(self):
        flags = {flag for flag in parsed_flags() if len(flag) > 1}
        self.assertEqual(set(bash_completions("toge", "-")), {f"-{f}" for f in flags})
        self.assertEqual(set(bash_completions("toge", "--")), {f"--{f}" for f in flags})

    def test_bash_completes_values_and_stops_after_double_dash(self):
        self.assertEqual(bash_completions("toge", "-sort", "na"), ["name-asc", "name-desc"])
        self.assertEqual(bash_completions("toge", "--", "--js"), [])
        self.assertEqual(bash_completions("toge", "-n", "-"), [])
        self.assertEqual(bash_completions("toge", "doc"), ["doctor"])
        self.assertEqual(bash_completions("toge", "report", "doc"), [])

    def test_media_filters_are_completed(self):
        names = ["width", "height", "aspect", "orientation", "duration", "artist", "album", "title"]
        zsh = (COMPLETIONS / "_toge").read_text()
        fish = (COMPLETIONS / "toge.fish").read_text()
        for name in names:
            with self.subTest(name=name):
                self.assertEqual(bash_completions("toge", "x", name[:-1]), [f"{name}:"])
                self.assertIn(f" -a '{name}:", fish)
                self.assertRegex(zsh, rf"\b{name}\b")
        self.assertEqual(bash_completions("toge", "orientation", ":", "p"), ["portrait"])
        self.assertEqual(bash_completions("toge", "width", ":", "9"), [])

    def test_bash_completes_custom_filters_by_macro(self):
        with tempfile.TemporaryDirectory() as config:
            file = pathlib.Path(config) / "toge" / "filters.toml"
            file.parent.mkdir()
            file.write_text(
                '[[filter]]\nname = "Rust code"\nmacro_name = "rust"\nquery = "ext:rs"\n\n'
                '[[filter]]\nname = "Large files"\nquery = "size:>1gb"\n'
            )
            with mock.patch.dict(os.environ, XDG_CONFIG_HOME=config):
                self.assertEqual(bash_completions("toge", "-filter", ""), ["rust"])
                self.assertEqual(bash_completions("toge", "--filter", "x"), [])

    def test_zsh_and_fish_cover_every_flag(self):
        zsh = (COMPLETIONS / "_toge").read_text()
        fish = (COMPLETIONS / "toge.fish").read_text()
        for flag in sorted(parsed_flags()):
            with self.subTest(flag=flag):
                self.assertRegex(zsh, rf"[{{,)*]-{re.escape(flag)}[,}}\[]")
                if len(flag) == 1:
                    self.assertRegex(fish, rf"-s {flag} ")
                else:
                    self.assertIn(f"-o {flag} -l {flag} ", fish)

    @needs("zsh")
    def test_zsh_syntax(self):
        run("zsh", "-n", COMPLETIONS / "_toge")

    @needs("fish")
    def test_fish_syntax(self):
        run("fish", "--no-execute", COMPLETIONS / "toge.fish")


class ManPageTest(unittest.TestCase):
    def test_documents_every_flag(self):
        page = (PACKAGING / "man/toge.1").read_text().replace("\\-", "-")
        for flag in sorted(parsed_flags()):
            with self.subTest(flag=flag):
                self.assertRegex(page, rf"(?<![\w-])--?{re.escape(flag)}(?![\w-])")

    @needs("groff")
    def test_renders_without_warnings(self):
        result = run("groff", "-man", "-Tascii", "-ww", PACKAGING / "man/toge.1")
        self.assertEqual(result.stderr, "")


class PackagingTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = pathlib.Path(self.tmp.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        # Real dynamically linked ELF binaries so dpkg-shlibdeps, rpmbuild
        # %check (`--version`), and AppImage execution work regardless of
        # whether the host's coreutils uses multicall argv[0] dispatch.
        compiler = shutil.which("cc") or shutil.which("gcc") or shutil.which("clang")
        if compiler:
            src = self.root / "fixture.c"
            src.write_text('#include <stdio.h>\nint main(void) { puts("toge-test-fixture"); return 0; }\n')
            base = self.root / "fixture-bin"
            run(compiler, src, "-o", base)
            for name in ("toge", "toged", "toge-ui"):
                shutil.copy(base, self.bin / name)
        else:
            for name in ("toge", "toged", "toge-ui"):
                shutil.copy(shutil.which("env"), self.bin / name)

    def assert_client_runs_under_both_names(self, bin_dir):
        """`toge-ui` runs, and the former name `toge-slint` is a relative link to it."""
        link = bin_dir / "toge-slint"
        self.assertFalse((bin_dir / "toge-ui").is_symlink())
        self.assertTrue(link.is_symlink())
        self.assertEqual(os.readlink(link), "toge-ui")
        version = run(bin_dir / "toge-ui", "--version").stdout
        self.assertTrue(version.strip())
        self.assertEqual(run(link, "--version").stdout, version)

    def files_below(self, root):
        return {str(p.relative_to(root)) for p in root.rglob("*") if p.is_file()}

    def test_stable_versions_match_workspace(self):
        version = workspace_version()
        if "-" in version:
            self.skipTest("packages track stable versions")
        spec = (PACKAGING / "toge.spec").read_text()
        pkgbuild = (PACKAGING / "aur/PKGBUILD").read_text()
        self.assertEqual(re.search(r"^Version:\s+(\S+)", spec, re.M).group(1), version)
        self.assertEqual(re.search(r"^pkgver=(\S+)", pkgbuild, re.M).group(1), version)

    @needs("cargo", "git")
    def test_set_version_updates_packages_for_stable_releases_only(self):
        repo = self.root / "repo"
        for name in ("Cargo.toml", "packaging/toge.spec", "packaging/aur/PKGBUILD"):
            (repo / name).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(REPO / name, repo / name)
        shutil.copytree(REPO / "scripts/release", repo / "scripts/release")
        # `cargo metadata` needs the member crates to exist.
        for crate in ("toge-core", "toged", "toge", "toge-ui"):
            (repo / crate / "src").mkdir(parents=True)
            (repo / crate / "src/lib.rs").touch()
            (repo / crate / "Cargo.toml").write_text(
                f'[package]\nname = "{crate}"\nversion.workspace = true\n'
            )
        run("git", "init", "-q", cwd=repo)
        spec, pkgbuild = repo / "packaging/toge.spec", repo / "packaging/aur/PKGBUILD"
        pkgbuild.write_text(pkgbuild.read_text().replace("pkgrel=1", "pkgrel=4"))

        run("bash", "scripts/release/set-version.sh", "7.8.9", cwd=repo)
        self.assertRegex(spec.read_text(), r"(?m)^Version:        7\.8\.9$")
        self.assertRegex(spec.read_text(), r"(?m)^Release:        1%\{\?dist\}$")
        self.assertIn("\npkgver=7.8.9\npkgrel=1\n", pkgbuild.read_text())

        run("bash", "scripts/release/set-version.sh", "8.0.0-beta.1", cwd=repo)
        self.assertIn('version = "8.0.0-beta.1"', (repo / "Cargo.toml").read_text())
        self.assertIn("7.8.9", spec.read_text())
        self.assertIn("pkgver=7.8.9", pkgbuild.read_text())

    def test_install_files_layout(self):
        dest = self.root / "dest"
        run(PACKAGING / "install-files.sh", dest, self.bin)
        self.assertEqual(self.files_below(dest), INSTALLED)
        for path in INSTALLED:
            mode = (dest / path).stat().st_mode & 0o777
            self.assertEqual(mode, 0o755 if "/bin/" in path else 0o644, path)
        self.assert_client_runs_under_both_names(dest / "usr/bin")
        # Installing again over an existing link must still work.
        run(PACKAGING / "install-files.sh", dest, self.bin)
        self.assert_client_runs_under_both_names(dest / "usr/bin")

    def test_spec_lists_every_installed_file(self):
        files = (PACKAGING / "toge.spec").read_text().split("%files\n")[1]
        for macro, path in (("_bindir", "usr/bin"), ("_datadir", "usr/share"), ("_mandir", "usr/share/man")):
            files = files.replace(f"%{{{macro}}}", path)
        listed = {line.rstrip("*") for line in files.splitlines() if line.startswith("usr/")}
        self.assertEqual(listed, INSTALLED)

    @needs("rpmspec")
    def test_spec_parses(self):
        run("rpmspec", "--parse", PACKAGING / "toge.spec")

    @needs("desktop-file-validate")
    def test_desktop_entry_is_valid(self):
        run("desktop-file-validate", PACKAGING / "toge.desktop")

    def test_appdir_dispatches_by_name(self):
        for name in ("toge", "toged", "toge-ui"):
            (self.bin / name).write_text(f'#!/bin/sh\necho {name} "$@"\n')
        run(PACKAGING / "appimage/build-appimage.sh", "--appdir-only", self.bin, self.root)
        appdir = self.root / "Toge.AppDir"
        for name in ("toge.desktop", "toge.svg", ".DirIcon"):
            self.assertTrue((appdir / name).is_file(), name)
        for argv0, expected in (
            ("./toge-0.3.0-x86_64.AppImage", "toge-ui"),
            ("/home/u/bin/toge", "toge"),
            ("toged", "toged"),
            ("/home/u/bin/toge-slint", "toge-ui"),
        ):
            output = run(appdir / "AppRun", "a b", env={**os.environ, "ARGV0": argv0}).stdout
            self.assertEqual(output, f"{expected} a b\n")
        self.assert_client_runs_under_both_names(appdir / "usr/bin")

    @needs("dpkg", "dpkg-deb", "dpkg-shlibdeps")
    def test_deb_builds_with_library_dependencies(self):
        out = self.root / "out"
        run(PACKAGING / "deb/build-deb.sh", self.bin, out)
        (deb,) = out.glob("toge_*.deb")
        depends = run("dpkg-deb", "-f", deb, "Depends").stdout
        self.assertRegex(depends, r"libc6 \(>= [\d.]+\)")
        self.assertIn("libxkbcommon0", depends)
        run("dpkg-deb", "-x", deb, self.root / "x")
        expected = {f"{p}.gz" if p.endswith("toge.1") else p for p in INSTALLED}
        expected |= {"usr/share/doc/toge/copyright", "usr/share/doc/toge/changelog.gz"}
        self.assertEqual(self.files_below(self.root / "x"), expected)
        self.assert_client_runs_under_both_names(self.root / "x/usr/bin")

    @needs("rpmbuild", "rpm", "desktop-file-validate")
    def test_rpm_packages_prebuilt_binaries(self):
        out = self.root / "out"
        run(PACKAGING / "rpm/build-rpm.sh", self.bin, out)
        (rpm,) = out.glob("*.rpm")
        version = workspace_version().replace("-", "~")
        self.assertEqual(rpm.name, f"toge-{version}-1.{os.uname().machine}.rpm")
        files = run("rpm", "-qpl", rpm).stdout.splitlines()
        listed = {path.lstrip("/").removesuffix(".gz") for path in files}
        self.assertLessEqual(INSTALLED, listed)
        links = run("rpm", "-qp", "--qf", "[%{FILENAMES} %{FILELINKTOS}\\n]", rpm).stdout
        self.assertIn("/usr/bin/toge-slint toge-ui\n", links)
        self.assertIn("libc.so.6", run("rpm", "-qp", "--requires", rpm).stdout)

    @unittest.skipUnless(os.environ.get("APPIMAGETOOL"), "APPIMAGETOOL is not set")
    def test_appimage_builds_and_runs(self):
        out = self.root / "out"
        run(PACKAGING / "appimage/build-appimage.sh", self.bin, out)
        (image,) = out.glob("*.AppImage")
        self.assertEqual(image.name, f"toge-{workspace_version()}-{os.uname().machine}.AppImage")
        env = {**os.environ, "APPIMAGE_EXTRACT_AND_RUN": "1"}
        out_text = run(image, "--version", env=env).stdout
        self.assertTrue(
            "toge-test-fixture" in out_text or "coreutils" in out_text,
            f"unexpected --version output: {out_text!r}",
        )

    def fake_repo(self, *names):
        """A checkout whose package builders are stubs writing one named file."""
        repo = self.root / "repo"
        script = repo / "scripts/release/package-native.sh"
        script.parent.mkdir(parents=True)
        shutil.copy(REPO / "scripts/release/package-native.sh", script)
        for builder, name in zip(
            ("deb/build-deb.sh", "rpm/build-rpm.sh", "appimage/build-appimage.sh"), names
        ):
            path = repo / "packaging" / builder
            path.parent.mkdir(parents=True)
            command = f'echo "$1" >"$2/{name}"' if name else ":"
            path.write_text(f'#!/bin/sh\nmkdir -p "$2"\n{command}\n')
            path.chmod(0o755)
        return repo, script

    def test_native_packages_get_verifiable_checksums(self):
        names = ("toge_1.0.0_amd64.deb", "toge-1.0.0-1.x86_64.rpm", "toge-1.0.0-x86_64.AppImage")
        repo, script = self.fake_repo(*names)
        (repo / "dist").mkdir()
        (repo / "dist/toge-v1.0.0-linux-x86_64.tar.gz").touch()
        run(script, env={**os.environ, "APPIMAGETOOL": "unused"})
        expected = {*names, *(f"{name}.sha256" for name in names)}
        expected.add("toge-v1.0.0-linux-x86_64.tar.gz")
        self.assertEqual(self.files_below(repo / "dist"), expected)
        for name in names:
            run("sha256sum", "-c", f"{name}.sha256", cwd=repo / "dist")

    def test_native_packaging_fails_when_a_package_is_missing(self):
        _, script = self.fake_repo("toge.deb", None, "toge.AppImage")
        with self.assertRaises(subprocess.CalledProcessError):
            run(script, env={**os.environ, "APPIMAGETOOL": "unused"})

    def fetch_appimagetool(self, machine):
        """Run the fetch script with stub `curl` and `uname` commands."""
        stubs = self.root / "stubs"
        stubs.mkdir()
        for name, body in (
            ("uname", f"echo {machine}"),
            ("curl", 'while [ "$1" != -o ]; do shift; done; echo tampered >"$2"'),
        ):
            (stubs / name).write_text(f"#!/bin/sh\n{body}\n")
            (stubs / name).chmod(0o755)
        return subprocess.run(
            [PACKAGING / "appimage/fetch-appimagetool.sh", self.root / "tools"],
            env={**os.environ, "PATH": f"{stubs}:{os.environ['PATH']}"},
            capture_output=True,
            text=True,
        )

    def test_fetched_appimagetool_must_match_its_checksum(self):
        result = self.fetch_appimagetool("aarch64")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("FAILED", result.stderr + result.stdout)
        self.assertFalse((self.root / "tools").exists())

    def test_fetching_appimagetool_rejects_unknown_architectures(self):
        result = self.fetch_appimagetool("riscv64")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no pinned appimagetool for riscv64", result.stderr)


class SyntaxTest(unittest.TestCase):
    def test_shell_scripts_parse(self):
        scripts = [
            *REPO.glob("scripts/**/*.sh"),
            *PACKAGING.glob("**/*.sh"),
            PACKAGING / "appimage/AppRun",
            PACKAGING / "aur/PKGBUILD",
            COMPLETIONS / "toge.bash",
        ]
        for script in scripts:
            shell = "sh" if script.read_text().startswith("#!/bin/sh") else "bash"
            with self.subTest(script=str(script.relative_to(REPO))):
                run(shell, "-n", script)

    @unittest.skipIf(yaml is None, "missing PyYAML")
    def test_workflows_parse(self):
        for workflow in (REPO / ".github/workflows").glob("*.yml"):
            with self.subTest(workflow=workflow.name):
                parsed = yaml.safe_load(workflow.read_text())
                # YAML 1.1 reads the `on` key as true.
                self.assertIn(True, parsed)
                for name, job in parsed["jobs"].items():
                    self.assertTrue("steps" in job or "uses" in job, name)


if __name__ == "__main__":
    unittest.main()
