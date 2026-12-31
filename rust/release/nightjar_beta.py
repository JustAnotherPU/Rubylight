"""Nightjar's daily beta, vX.Y.Z-beta.N: the app's side of beta.yml. beta.py has the host's side, and picks the commit of
main and the number both share.

  python rust/release/nightjar_beta.py --clone <folder> --commit <sha of main> --tag <tag> [--rehearse]

It finds nightjar's commit with the same files as client/ has there: the mirror brings a commit over once Nightjar's checks
passed (nightjar-mirror.yml). On top of it, outside any branch, it tags one commit that only sets the version and adds the
release text. The tag starts nightjar's release.yml, which builds, signs and publishes it like any release, and clears it
away if that fails. There is none while a release is under way or when the app didn't change since its last beta. Before the
tag it deletes what the new beta makes superfluous: betas older than the newest full release, of the newer ones all but the
newest seven, betas that were never published, and the release candidates of before 8.3.2.

`folder` is a clone of nightjar with its whole history. Without --rehearse, which only prints the text, the token in GH_TOKEN
must be allowed to write there.
"""
import argparse, pathlib, re, sys
import beta
from beta import NIGHTJAR, Refused, git, key, newest
sys.path.append(str(beta.ROOT / 'tools'))
import nightjar_notes

PAGE = f'https://github.com/{NIGHTJAR}'
# What the app is made of: all but texts, store pages and what only runs on GitHub.
APP = ['.', *(f':(exclude){path}' for path in ('*.md', 'docs', 'fastlane', 'store-assets', '.github', 'LICENSE.txt'))]
GRADLE, NOTES = 'app/build.gradle', 'RELEASE_NOTES.md'
VERSION_NAME = re.compile(r'(?m)^(\s*versionName ")([^"]*)(")$')


def bullets(text, path):
    """A fragment as beta.news reads it: no topic, and the lines of its bullets."""
    return '', [f'- {bullet}' for section in nightjar_notes.parse(text, path).values() for bullet in section]


def under_way(clone, commit, full):
    """The version nightjar's main already bears without a release."""
    version = VERSION_NAME.search(git('show', f'{commit}:{GRADLE}', tree=clone))[2]
    return None if f'v{version}' == full else version


def notes(tag, commit, previous, full, lines, told):
    version, files = tag[1:], f'{PAGE}/releases/download/{tag}'
    desktop = f'{files}/nightjar-desktop-{version}'
    downloads = (
        f'**[Download for Android]({files}/nightjar-{version}.apk)** · [Windows]({desktop}-windows-x86_64-setup.exe) '
        f'([ARM]({desktop}-windows-arm64-setup.exe)) · [Debian and Ubuntu]({desktop}-linux-x86_64.deb) · '
        f'[Fedora and openSUSE]({desktop}-linux-x86_64.rpm) · [AppImage]({desktop}-x86_64.AppImage) · '
        f'[LG TV]({files}/com.butterpollo.nightjar_{version}_arm.ipk)')
    return beta.page('Nightjar', PAGE, downloads, 'Settings → App → Beta releases', 'turn off **Beta releases** and install',
                     tag, commit, previous, full, lines, told)


def mirrored(clone, commit):
    """nightjar's newest commit with the files client/ has in this commit of Rubylight."""
    files = git('rev-parse', f'{commit}:client')
    for line in git('log', '--format=%H %T', 'origin/main', tree=clone).splitlines():
        made, tree = line.split()
        if tree == files:
            return made
    raise Refused(f"nightjar has no commit with the client/ of {commit}: the mirror brings it over once Nightjar's checks passed there")


def outdated(clone, app, tags):
    """The betas a full release replaced, those beyond the newest seven, those that were never published and have a newer one, and the
    candidates a beta contains."""
    full, last = newest(app, beta=False), newest(app, beta=True)
    published = {made['tag'] for made in app if not made['draft']}
    surplus = sorted((made['tag'] for made in app if made['bot'] and made['tag'] in published and key(made['tag']) and '-' in made['tag']),
                     key=key)[:-beta.KEEP]
    for tag in sorted({made['tag'] for made in app} | set(tags)):
        if key(tag) and '-' in tag and (key(tag) < key(full) or tag in surplus or tag not in published and last and key(tag) < key(last)):
            yield tag
        # As a beta, a candidate was one commit beside main.
        elif beta.CANDIDATE.fullmatch(tag) and last and beta.contains(last, f'{tag}^', clone):
            yield tag


def make(clone, main, tag, rehearse):
    def none(why):
        print(f'::notice::no beta of Nightjar today: {why}')

    app, version = beta.releases(NIGHTJAR), tag[1:]
    full, last = newest(app, beta=False), newest(app, beta=True)
    if not full or not key(tag) or '-' not in tag or key(tag) <= key(full):
        raise Refused(f'{tag} is no beta newer than the full release {full}')
    commit = mirrored(clone, main)
    if bears := under_way(clone, commit, full):
        return none(f'the release of {bears} is under way')
    previous = last if last and key(last) > key(full) else full
    if not (lines := beta.changes(previous, commit, APP, clone)):
        return none(f"the app didn't change since {previous}")
    tags = beta.app_tags('v')
    if tag in tags:
        raise Refused(f'{tag} is there already: start a new beta instead of running this one again')
    text = notes(tag, commit, previous, full, lines, beta.news(previous, commit, 'notes.d', bullets, clone))
    print(text)
    if rehearse:
        return
    for old in outdated(clone, app, tags):
        for made in app:
            if made['tag'] == old:
                beta.send('DELETE', f'releases/{made["id"]}', repository=NIGHTJAR)
        if old in tags:
            beta.send('DELETE', f'git/refs/tags/{old}', repository=NIGHTJAR)
        print(f'deleted {old}')
    git('checkout', '--quiet', '--detach', commit, tree=clone)
    gradle, texts = clone / GRADLE, clone / NOTES
    gradle.write_text(VERSION_NAME.sub(rf'\g<1>{version}\g<3>', gradle.read_text(encoding='utf-8'), count=1), encoding='utf-8', newline='\n')
    before, heading, after = texts.read_text(encoding='utf-8').partition('\n## New in ')
    texts.write_text(f'{before}\n## New in {version}\n\n{text}{heading}{after}', encoding='utf-8', newline='\n')
    git('commit', '--quiet', '-m', f'Nightjar {version}: only the version and its text, on top of {commit[:10]}', '--', GRADLE, NOTES, tree=clone)
    git('-c', 'credential.helper=!gh auth git-credential', 'push', '--quiet', 'origin', f'HEAD:refs/tags/{tag}', tree=clone)
    print(f'::notice::{PAGE}/actions/workflows/release.yml builds and publishes {tag}, {len(lines)} changes since {previous}')


def main(arguments=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument('--clone', type=pathlib.Path, required=True)
    parser.add_argument('--commit', required=True)
    parser.add_argument('--tag', required=True)
    parser.add_argument('--rehearse', action='store_true')
    args = parser.parse_args(arguments)
    try:
        make(args.clone, args.commit, args.tag, args.rehearse)
    except Refused as reason:
        print(f'::error::{reason}', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
