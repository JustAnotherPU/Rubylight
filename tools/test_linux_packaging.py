#!/usr/bin/env python3
"""Linux package metadata and postinstall scriptlet invariants."""
import os
import pathlib
import re
import shutil
import subprocess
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

    def test_the_group_for_early_controllers_comes_before_the_rules_that_name_it(self):
        # udev reads a group's number with its rules and doesn't read them again before they change,
        # so the group has to be there before the files are.
        create = "echo 'g rubylight-input -' | systemd-sysusers -"
        for script in (ROOT / 'preinstall.sh', ROOT.parent / 'debian/preinst', ROOT.parent / 'arch/rubylight.install'):
            self.assertIn(create, script.read_text(encoding='utf-8'), script)
            if sh := _posix_shell('sh'):
                syntax = subprocess.run([sh, '-n', str(script)], capture_output=True, text=True)
                self.assertEqual(syntax.returncode, 0, syntax.stderr)
        package = (ROOT / 'package.sh').read_text(encoding='utf-8')
        for hook in ('preinstall', 'preupgrade'):
            self.assertIn(f'{hook}: packaging/linux/preinstall.sh\n', package)
        stage = (ROOT / 'stage.sh').read_text(encoding='utf-8')
        self.assertIn('packaging/linux/sysusers.conf "$prefix/lib/sysusers.d/rubylight-input.conf"', stage)
        group = re.search(r'^g (\S+) -$', (ROOT / 'sysusers.conf').read_text(encoding='utf-8'), re.MULTILINE)
        self.assertIsNotNone(group)
        # Nobody is a member from the start, and the ordinary rule works without the group.
        self.assertNotRegex((ROOT / 'sysusers.conf').read_text(encoding='utf-8'), r'(?m)^m ')
        self.assertNotIn(group[1], (ROOT / '60-rubylight-input.rules').read_text(encoding='utf-8'))
        for name in ('45-rubylight-early-input', '71-rubylight-early-controllers'):
            self.assertIn(name, stage)
            rules = (ROOT / f'{name}.rules').read_text(encoding='utf-8')
            for line in rules.splitlines():
                if 'MODE=' in line:
                    self.assertIn(f'GROUP="{group[1]}", MODE="0660"', line)
                    # On a PC that doesn't use this, the devices stay as they are. Only the host
                    # makes the early ones. udev applies a static node's line without its conditions.
                    if 'RUBYLIGHT_EARLY' not in line:
                        members = f'PROGRAM=="/usr/bin/getent group {group[1]}", RESULT=="{group[1]}:*:*:?*", '
                        self.assertIn(members + 'GROUP=', line)
                    self.assertNotIn('static_node=', line)
            if udevadm := shutil.which('udevadm'):
                verify = subprocess.run([udevadm, 'verify', '--no-style', '--resolve-names=never', str(ROOT / f'{name}.rules')], capture_output=True, text=True)
                # Older systems have no such command.
                self.assertTrue(verify.returncode == 0 or 'verify' in verify.stderr.split('.rules')[0], verify.stderr)
        # Programs that open the devices for a group of their own come from 50 on.
        self.assertEqual([path.name for path in ROOT.glob('*early-input.rules')], ['45-rubylight-early-input.rules'])

    def test_nix_builds_the_pinned_pyrowave(self):
        pinned = re.search(r'^PINNED_COMMIT=(\w+)$', (ROOT.parent.parent / 'rust/tools/build_pyrowave.sh').read_text(encoding='utf-8'), re.MULTILINE)
        nix = (ROOT.parent / 'nix/pyrowave.nix').read_text(encoding='utf-8')
        self.assertIn(f'commit = "{pinned[1]}";', nix, 'update the commit and the hashes in packaging/nix/pyrowave.nix')

    def test_nix_runs_its_own_getent_in_the_rules(self):
        package = (ROOT.parent / 'nix/package.nix').read_text(encoding='utf-8')
        self.assertIn('--replace-fail /usr/bin/getent ${getent}/bin/getent', package)

    def test_nix_finds_the_graphics_drivers_libraries(self):
        package = (ROOT.parent / 'nix/package.nix').read_text(encoding='utf-8')
        # autoPatchelfHook drops what another hook adds before it.
        self.assertIn('appendRunpaths = [ "/run/opengl-driver/lib" ];', package)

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


if __name__ == '__main__':
    unittest.main()
