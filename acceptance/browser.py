"""Drive the native inspector from Chromium and verify the results through vb."""
import argparse
import json
from pathlib import Path
import subprocess
from urllib.parse import urlsplit, parse_qs
import sys
from playwright.sync_api import sync_playwright, expect
from harness import clean_env, client, scratch, server


def check(condition, message):
    if not condition:
        raise AssertionError(message)


def mounted(browser, example, binary, home, url, cases):
    # This directory belongs to the temporary server started by this test.
    saved = next((home / 'config' / 'board' / 'local').glob('*.json'))
    env = clean_env(home)
    env.update(BOARD_URL=url, BOARD_TOKEN=json.loads(saved.read_text())['token'],
               INSPECT_PATH='/board', BOARD_PROFILE='factory/run')
    service = subprocess.Popen([str(example.resolve(strict=True))], cwd=home, env=env,
                               stdout=subprocess.PIPE, text=True)
    try:
        origin = service.stdout.readline().strip()
        page = browser.new_page()
        page.set_default_timeout(6000)
        page.goto(origin)
        page.locator('main input[name=profile]').fill('tester')
        page.locator('button[value=profile]').click()
        expect(page.locator('nav footer summary')).to_contain_text('tester')
        page.locator('nav a[href="/board/activity"]').click()
        page.locator('main input.channel').fill('mounted')
        page.locator('main .composer textarea').fill('tenant activity')
        page.locator('main .send').click()
        expect(page.locator('aside .body')).to_have_text('tenant activity')
        expect(page.locator('main .end small')).to_have_text('● live')
        read = client(binary, ['read', 'mounted', '--json'], home, url)
        message = json.loads(read.stdout)['threads'][0]['message']
        check(message['by']['profile'] == 'tester', 'mounted app wrote as the wrong profile')
        page.close()
        cases.append('shared inspector profile selection and posting under /board')
        print('passed', cases[-1], flush=True)
    finally:
        service.terminate()
        service.wait(timeout=5)
        service.stdout.close()


def exercise(browser, binary, home, url, screenshots, cases):
    origin = url.split('/api/board')[0]
    errors = []

    def record(name):
        cases.append(name)
        print('passed', name, flush=True)

    def cli(*args):
        result = client(binary, [*args, '--json'], home, url)
        check(result.returncode == 0, result.stderr[:150])
        return json.loads(result.stdout)

    page = browser.new_page(viewport=dict(width=1220, height=780), color_scheme='light')
    page.set_default_timeout(6000)
    page.on('pageerror', lambda error: errors.append(str(error)))

    def act(selector):
        with page.expect_navigation(wait_until='domcontentloaded'):
            page.locator(selector).click()
        check('/action' not in page.url, page.locator('body').inner_text()[:280])

    def tool(parent, caption):
        page.locator(parent).get_by_text(caption, exact=True).first.click()

    page.goto(origin)
    page.locator('nav .new summary').click()
    page.locator('nav input[name=channel]').fill('dev/release')
    act('nav button[value=channel]')
    expect(page.locator('main .top strong')).to_have_text('#dev/release')
    record('create channel')

    compose = 'main .composer'
    page.locator(compose + ' textarea').fill('Ready for **review** <draft>')
    tool(compose, 'labels')
    page.locator(compose + ' input[name=labels]').fill('state=open, stage=beta')
    tool(compose, 'files')
    page.locator(compose + ' input[type=file]').set_input_files({
        'name': 'release notes.txt', 'mimeType': 'text/plain', 'buffer': b'approved\n'
    })
    act(compose + ' .send')
    first = parse_qs(urlsplit(page.url).query)['thread'][0]
    expect(page.locator('aside .body')).to_contain_text('Ready for review <draft>')
    posted = cli('read', first)['message']
    check(posted['labels'] == {'state': 'open', 'stage': 'beta'}, 'labels changed')
    check(posted['attachments'][0]['name'] == 'release notes.txt', 'upload lost filename')
    with page.expect_download() as result:
        page.locator('aside button[value=attachment]').click()
    download = result.value
    check(download.suggested_filename == 'release notes.txt', 'download lost filename')
    check(Path(download.path()).read_bytes() == b'approved\n', 'different file contents')
    record('multipart message, escaped markup, labels and download')

    page.locator('aside .composer textarea').fill('Running checks')
    with page.expect_navigation(wait_until='domcontentloaded'):
        page.locator('aside .composer textarea').press('Enter')
    check(cli('read', first)['replies'][0]['text'] == 'Running checks', 'Enter failed to post')
    record('thread reply with Enter')

    root = 'aside .row:first-child'
    page.locator(root + ' .tools summary').click()
    page.locator(root + ' input[name=emoji]').fill('eyes')
    act(root + ' .tools button[value=react]')
    check(bool(cli('read', first)['message']['reactions']), 'missing reaction')
    page.locator(root + ' .tools summary').click()
    page.locator(root + ' .tools textarea').fill('Ready for **review**')
    act(root + ' button[value=edit]')
    check(cli('read', first)['message']['text'] == 'Ready for **review**', 'edit did not persist')
    record('reaction and edit')

    page.locator(root + ' .tools summary').click()
    act(root + ' button[value=make-task]')
    act('aside button[value=task-claim]')
    expect(page.locator('aside .task')).to_contain_text('claimed')
    act('aside button[value=task-renew]')
    page.locator('aside input[name=result]').fill('all checks passed')
    act('aside button[value=task-complete]')
    task = cli('read', first)['message']['task']
    check(task['state'] == 'completed' and task['result'] == 'all checks passed', 'claim completion failed')
    record('task claim, renew and complete')

    expect(page.locator('main .end small')).to_have_text('● live')
    page.locator('aside .composer textarea').fill('keep this draft')
    cli('typing', first, 'validating', '--lease', '20s', '--as', 'ci')
    expect(page.locator('aside .typing')).to_contain_text('validating', timeout=12000)
    cli('reply', first, 'Live update', '--as', 'ci')
    expect(page.locator('aside .typing')).to_be_empty(timeout=12000)
    expect(page.locator('aside .feed')).to_contain_text('Live update', timeout=18000)
    expect(page.locator('aside .composer textarea')).to_have_value('keep this draft')
    record('typing presence and live reply leave the draft intact')
    if screenshots:
        page.screenshot(path=str(screenshots / 'thread.png'))
    page.locator('aside .composer textarea').clear()
    page.locator('aside a[aria-label="Close thread"]').click()
    page.locator('main .composer textarea').fill('remind tomorrow')
    tool('main .composer', 'schedule')
    page.locator('main input[name=in]').fill('1d')
    act('main button[value=schedule]')
    expect(page.locator('main .feed')).to_contain_text('remind tomorrow')
    act('main button[value=unschedule]')
    expect(page.locator('main .feed')).to_contain_text('canceled')
    record('schedule and cancel')

    page.goto(origin + '/activity')
    page.locator('nav footer summary').click()
    page.locator('nav input[name=profile]').fill('reviewer')
    act('nav button[value=profile]')
    expect(page.locator('nav footer summary')).to_contain_text('reviewer')
    page.locator('main .composer input[name=channel]').fill('dev/release')
    page.locator('main .composer textarea').fill('Checked as profile')
    act('main .send')
    second = parse_qs(urlsplit(page.url).query)['thread'][0]
    check(cli('read', second)['message']['by']['profile'] == 'reviewer', 'wrong profile')
    record('profile switch and post')
    page.locator(root + ' .tools summary').click()
    act(root + ' button[value=add]')
    page.goto(origin)
    expect(page.locator('main .feed')).to_contain_text('Checked as profile')
    act('main button[value=remove]')
    expect(page.locator('main .feed')).not_to_contain_text('Checked as profile')
    record('add to inbox and remove')

    page.set_viewport_size(dict(width=390, height=844))
    page.emulate_media(color_scheme='dark')
    page.goto(origin + '/activity?thread=' + first)
    expect(page.locator('aside')).to_be_visible()
    check(page.evaluate('document.body.scrollWidth <= innerWidth'), 'mobile layout overflows')
    if screenshots:
        page.screenshot(path=str(screenshots / 'mobile.png'))
    page.locator('aside a.mobile').click()
    expect(page.locator('nav')).to_be_visible()
    page.locator('nav a[href="/tasks"]').click()
    expect(page.locator('main .top strong')).to_have_text('tasks')
    record('mobile dark mode and sidebar navigation')
    check(not errors, 'page error: ' + '; '.join(errors))
    page.close()

    plain = browser.new_page(java_script_enabled=False)
    plain.set_default_timeout(6000)
    plain.goto(origin + '/activity')
    plain.locator('main .composer input[name=channel]').fill('ops')
    plain.locator('main .composer textarea').fill('Rendered on the server')
    with plain.expect_navigation(wait_until='domcontentloaded'):
        plain.locator('main .send').click()
    expect(plain.locator('aside .body')).to_have_text('Rendered on the server')
    check(cli('read', 'ops')['threads'][0]['message']['text'] == 'Rendered on the server', 'missing SSR post')
    plain.close()
    record('post and open thread with JavaScript disabled')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('report', type=Path)
    parser.add_argument('--browser', type=Path, help='Local Chromium executable')
    parser.add_argument('--screenshots', type=Path)
    parser.add_argument('--mount', type=Path, help='Also drive a shared inspector under /board')
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    result = dict(status='failed', passed=[])
    with scratch() as folder, sync_playwright() as pw:
        home = Path(folder)
        with server(args.binary, home, inspect=True) as url:
            browser = pw.chromium.launch(executable_path=args.browser.resolve() if args.browser else None)
            result['chromium'] = browser.version
            try:
                exercise(browser, args.binary, home, url, args.screenshots, result['passed'])
                if args.mount:
                    mounted(browser, args.mount, args.binary, home, url, result['passed'])
                result['status'] = 'passed'
            except Exception as error:
                if args.screenshots:
                    for number, context in enumerate(browser.contexts):
                        if context.pages:
                            context.pages[0].screenshot(path=str(args.screenshots / f'error-{number}.png'))
                print(error, file=sys.stderr)
                raise
            finally:
                args.report.write_text(json.dumps(result, indent=2, ensure_ascii=False) + '\n')
                browser.close()


if __name__ == '__main__':
    main()
