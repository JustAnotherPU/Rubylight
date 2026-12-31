#!/usr/bin/env python3
"""Linux package metadata and postinstall scriptlet invariants."""
import os
import pathlib
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent / 'packaging/linux'


def _posix_shell(name: str) -> str | None:
    if os.name != 'posix':
        return None
    return shutil.which(name)


class LinuxPackaging(unittest.TestCase):
    def test_postinstall_sets_sbin_path_before_admin_tools(self):
        script = ROOT / 'postinstall.sh'
        text = script.read_text(encoding='utf-8')
        if sh := _posix_shell('sh'):
            syntax = subprocess.run([sh, '-n', str(script)], capture_output=True, text=True)
            self.assertEqual(syntax.returncode, 0, syntax.stderr)

        path_match = re.search(
            r'^PATH="\$\{PATH:\+\$PATH:\}/usr/sbin:/sbin"$', text, re.MULTILINE
        )
        self.assertIsNotNone(
            path_match,
            'postinstall.sh must append /usr/sbin:/sbin to PATH for distros like openSUSE',
        )
        for tool in ('modprobe', 'udevadm', 'setcap'):
            tool_match = re.search(rf'\b{tool}\b', text)
            self.assertIsNotNone(tool_match, f'postinstall.sh missing {tool}')
            self.assertLess(
                path_match.start(),
                tool_match.start(),
                f'PATH must include /usr/sbin:/sbin before calling {tool}',
            )

    def test_rpm_recommends_setcap_and_libpsx_across_fedora_and_opensuse(self):
        script = ROOT / 'package.sh'
        text = script.read_text(encoding='utf-8')
        if bash := _posix_shell('bash'):
            syntax = subprocess.run([bash, '-n', str(script)], capture_output=True, text=True)
            self.assertEqual(syntax.returncode, 0, syntax.stderr)

        rpm_block = re.search(
            r'^\s+rpm:\n(?P<body>(?:^\s{4,}.*\n)+)', text, re.MULTILINE
        )
        self.assertIsNotNone(rpm_block, 'package.sh missing overrides.rpm block')
        recommends = re.search(
            r'^\s+recommends:\s*\[(?P<items>[^\]]+)\]',
            rpm_block.group('body'),
            re.MULTILINE,
        )
        self.assertIsNotNone(recommends, 'package.sh missing overrides.rpm.recommends')
        items = [item.strip().strip('"\'') for item in recommends.group('items').split(',')]

        self.assertIn(
            '/usr/sbin/setcap',
            items,
            'RPM recommends must request /usr/sbin/setcap so openSUSE pulls libcap-progs and Fedora/RHEL pulls libcap',
        )
        self.assertIn(
            'libpsx.so.2()(64bit)',
            items,
            'RPM recommends must request libpsx.so.2()(64bit) so openSUSE pulls libpsx2 and Fedora/RHEL pulls libcap',
        )
        self.assertNotIn(
            'libcap',
            items,
            'bare libcap does not provide setcap on openSUSE (use /usr/sbin/setcap + libpsx.so.2()(64bit))',
        )

    def test_driver_package_never_stops_apt(self):
        # DKMS's own hook fails a kernel's installation if the driver doesn't compile for it.
        dkms = ROOT.parent / 'dkms'
        self.assertIn("sed -i '/^AUTOINSTALL=/d'", (dkms / 'package-deb.sh').read_text(encoding='utf-8'))
        for name in ('build', 'postinst', 'prerm', 'postrm'):
            script = dkms / 'deb' / name
            if sh := _posix_shell('sh'):
                syntax = subprocess.run([sh, '-n', str(script)], capture_output=True, text=True)
                self.assertEqual(syntax.returncode, 0, syntax.stderr)
            if name != 'postinst':
                self.assertTrue(script.read_text(encoding='utf-8').endswith('\nexit 0\n'), name)

    def test_arch_builds_a_beta_and_sorts_it_before_the_release(self):
        bash = _posix_shell('bash')
        if not bash:
            self.skipTest('needs bash')
        recipe = (ROOT.parent / 'arch/PKGBUILD').read_text(encoding='utf-8')
        # The programs name themselves by Cargo's version, so stage.sh reads that itself.
        self.assertIn('stage.sh" "$srcdir" "$pkgdir"\n', recipe)
        with tempfile.TemporaryDirectory() as temp:
            root = pathlib.Path(temp)
            start = root / 'packaging/arch'
            start.mkdir(parents=True)
            (start / 'PKGBUILD').write_text(recipe, encoding='utf-8')
            for version, expected in (('8.3.2', '8.3.2'), ('8.3.2-beta.1', '8.3.2beta.1')):
                (root / 'Cargo.toml').write_text(f'[workspace.package]\nversion = "{version}"\n', encoding='utf-8')
                shown = subprocess.run(
                    [bash, '-c', 'startdir=$1; . "$1/PKGBUILD"; echo "$pkgver"', 'bash', str(start)],
                    capture_output=True, text=True, check=True,
                ).stdout.strip()
                self.assertEqual(shown, expected)
        if vercmp := _posix_shell('vercmp'):
            order = ['8.3.1', '8.3.2beta.9', '8.3.2beta.10', '8.3.2']
            for older, newer in zip(order, order[1:]):
                compared = subprocess.run([vercmp, older, newer], capture_output=True, text=True, check=True)
                self.assertEqual(compared.stdout.strip(), '-1', f'{older} {newer}')

    def test_every_package_makes_the_input_devices_usable_at_once(self):
        shell = _posix_shell('bash')
        if not shell:
            self.skipTest('needs bash')
        tools = 'modprobe() { echo modprobe "$@"; }; udevadm() { echo udevadm "$@"; }; setcap() { :; }; '
        def run(script):
            shown = subprocess.run([shell, '-c', tools + script], capture_output=True, text=True, check=True).stdout
            return [line for line in shown.splitlines() if line.startswith(('modprobe', 'udevadm'))]
        expected = run((ROOT / 'postinstall.sh').read_text(encoding='utf-8'))
        self.assertIn('modprobe -a uinput uhid', expected)
        install = (ROOT.parent / 'arch/rubylight.install').read_text(encoding='utf-8')
        for hook in ('post_install', 'post_upgrade'):
            self.assertEqual(run(f'{install}\n{hook}'), expected, hook)


if __name__ == '__main__':
    unittest.main()
