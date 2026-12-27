"""Use Chromium as a project owner, then verify changes through the real Board CLI."""
import argparse
from pathlib import Path
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright

from browser import check
from dogfood import Session
from harness import scratch, server


def exercise(browser, binary, home):
    session = Session(binary, home)
    page = browser.new_page(viewport=dict(width=1280, height=850), accept_downloads=True)
    page.set_default_timeout(6000)
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    main = page.locator('main')

    def click(label):
        page.get_by_text(label, exact=True).filter(visible=True).first.click()

    def fill(label, value):
        page.get_by_role('textbox', name=label, exact=True).fill(value)

    def check_width():
        check(page.locator('main .feed').evaluate('e => e.scrollWidth <= e.clientWidth'),
              'project page overflows the viewport')

    with server(binary, home, inspect=True) as url:
        session.url = url
        origin = url.split('/api/board')[0]
        thread = session.post('release', 'Shipping docs', profile='reviewer')
        page.goto(origin)
        click('projects')
        fill('Project name', 'Release 验收')
        fill('Description', 'Collect release assets')
        fill('Project instructions', 'Verify before shipping\nCheck links')
        click('create project')
        expect(main.locator('h1')).to_have_text('Release 验收')
        pid = urlsplit(page.url).path.rsplit('/', 1)[-1]
        click('pin')
        expect(main.get_by_role('button', name='unpin')).to_be_visible()

        click('＋ note')
        fill('Name', 'Checklist')
        fill('Content', '<script>alert(1)</script>\n中文')
        click('add resource')
        expect(main).to_contain_text('<script>alert(1)</script>')
        click('edit')
        fill('Content', 'Signed off')
        click('save resource')
        expect(main).to_contain_text('Signed off')
        click('＋ rule')
        fill('Name', 'Formatting')
        fill('Content', 'Format Rust sources')
        fill('Path patterns · one per line, optional', 'src/**/*.rs\ntests/*.rs')
        click('add resource')
        expect(main).to_contain_text('tests/*.rs')
        click('＋ link')
        fill('Name', 'Spec')
        fill('URL', 'https://example.org/design?x=1&y=2')
        click('add resource')
        expect(main).to_contain_text('Spec')
        print('passed project creation, pin, escaped text, note edit, rule and URL')

        # A Board filename can be longer than the project display name.
        filename = 'notes-' + 'x' * 160 + '.md'
        click('＋ file')
        fill('Display name · optional', 'Draft')
        page.locator('input[type=file]:visible').set_input_files(
            dict(name=filename, mimeType='text/plain', buffer=b'hello project'))
        click('add resource')
        main.locator('article').filter(has_text='↓ Draft').get_by_text('edit', exact=True).click()
        alias = page.get_by_role('textbox', name='Display name · optional', exact=True)
        expect(alias).to_have_value('Draft')
        alias.fill('Approved')
        click('save resource')
        with page.expect_download() as result:
            click('↓ Approved')
        check(result.value.suggested_filename == filename, 'download lost the source filename')
        check(Path(result.value.path()).read_bytes() == b'hello project', 'file changed')
        click('sharing & members')
        member = 'tailscale:user:someone@example.org'
        fill('Account ID', member)
        click('add or update')
        click('sharing & members')
        expect(main).to_contain_text(member)
        check_width()
        print('passed attachment upload, alias change, original file download and sharing')

        page.goto(origin + '/activity?thread=' + thread)
        click('actions')
        click('add to project')
        click('add thread')
        expect(main).to_contain_text('Shipping docs')
        main.locator('.projects a[href*="thread="]').click()
        expect(page.locator('aside')).to_contain_text('Shipping docs')
        page.get_by_label('Close thread').click()
        click('archive project')
        expect(main).to_contain_text('Archived')
        click('← all projects')
        expect(main).not_to_contain_text('Release 验收')
        click('archived')
        expect(main).to_contain_text('Release 验收')
        main.locator('.project-entry a').click()
        click('restore project')
        expect(main).to_contain_text('Signed off')

        page.set_viewport_size(dict(width=360, height=740))
        page.emulate_media(color_scheme='dark')
        for label in ['＋ file', '＋ rule', '← all projects']:
            click(label)
            check_width()
        page.get_by_role('searchbox', name='Search projects').fill('Signed off')
        click('search')
        expect(main).to_contain_text('Release 验收')
        check_width()
        print('passed binding an existing thread, archive, restore and mobile search')

    with server(binary, home, inspect=True) as url:
        session.url = url
        page.goto(url.split('/api/board')[0] + '/projects/' + pid)
        expect(main).to_contain_text('Resources · 5')
        click('remove')
        click('confirm removal')
        expect(main).to_contain_text('Resources · 4')
        project = session.api('projects', 'show', pid)['project']
        check(project['members'].get(member) == 'viewer', 'membership lost')
        check(project['pinned'] and not project['archived'], 'pin or archive state changed')
        check([r['kind'] for r in project['resources']] == ['rule', 'link', 'attachment', 'thread'],
              'resource order or removal changed after restart')
        check(project['resources'][-1]['value'] == thread, 'thread reference changed')
        print('passed SQLite restart, removal and CLI readback')

        # Two destinations have the same name. Identify the intended shared
        # project by its ID and move only the thread association.
        other = session.api('projects', 'create', 'Handoff')['project']['id']
        target = session.api('projects', 'create', 'Handoff')['project']['id']
        session.api('projects', 'share', target, member, 'viewer')
        main.locator('article').filter(has_text='Shipping docs').get_by_role('link', name='move', exact=True).click()
        picker = main.locator('#move-resource')
        expect(picker).to_contain_text('Members of the destination project')
        expect(picker.get_by_role('radio')).to_have_count(2)
        check_width()
        choice = picker.get_by_role('radio', name='Handoff ' + target)
        check(choice.evaluate('el => el.offsetWidth < el.parentElement.clientWidth / 2'),
              'radio takes a full row instead of sitting beside the destination')
        choice.check()
        click('move resource')
        expect(main.locator('h1')).to_have_text('Handoff')
        expect(main).to_contain_text('Shipping docs')
        check(urlsplit(page.url).path == '/projects/' + target, 'opened the wrong project')
        check(not session.api('projects', 'show', other)['project']['resources'], 'wrong destination')
        source = session.api('projects', 'show', pid)['project']
        check(source['resources'] == project['resources'][:-1], 'move affected other resources')
        moved = session.api('projects', 'show', target)['project']
        check(moved['resources'] == project['resources'][-1:], 'move changed the reference')
        check(session.message(thread)['text'] == 'Shipping docs', 'move changed the original post')
        print('passed moving a thread into a shared project with a duplicate name')
    check(not errors, 'page error: ' + '; '.join(errors))
    page.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path, help='Path to the native vb binary')
    parser.add_argument('--browser', type=Path, help='Local Chromium executable')
    args = parser.parse_args()
    with scratch() as folder, sync_playwright() as pw:
        downloads = Path(folder, 'downloads')
        downloads.mkdir()
        browser = pw.chromium.launch(executable_path=args.browser.resolve() if args.browser else None,
                                     downloads_path=downloads)
        try:
            print('Chromium', browser.version)
            exercise(browser, args.binary, Path(folder))
        finally:
            browser.close()


if __name__ == '__main__':
    main()
