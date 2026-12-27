"""Follow a checkout issue from a project to QA and hand the report to release."""
import argparse
import os
from pathlib import Path
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright

from browser import check
from dogfood import Session
from harness import scratch, server


PROJECT = '移动端结账改版'
HANDOFF = '发布交接'
ISSUE = '弱网下连续点击两次「提交订单」，订单列表出现两条记录。'
REVIEW = '回归验收 · 检查双击提交和断网重试'
FILE = 'checkout-regression.csv'
DATA = '场景,期望订单数,实测订单数\n双击提交,1,1\n断网重试,1,1\n'.encode()


def exercise(browser, binary, home, screenshots):
    session = Session(binary, home)
    page = browser.new_page(viewport=dict(width=1180, height=740), color_scheme='light')
    page.set_default_timeout(8000)
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    main = page.locator('main')
    aside = page.locator('aside')
    task = aside.locator('.task')
    actions = aside.locator('.row:first-child .tools')

    def capture(name):
        page.mouse.move(0, 0)
        page.evaluate('document.fonts.ready')
        for panel in page.locator('.feed:visible').all():
            check(panel.evaluate('el => el.scrollWidth <= el.clientWidth'), name + ' overflow')
        if screenshots:
            page.screenshot(path=screenshots / (name + '.png'))

    def click(text):
        main.get_by_text(text, exact=True).filter(visible=True).click()

    def fill(label, value):
        main.get_by_role('textbox', name=label, exact=True).fill(value)

    def show(pid):
        return session.api('projects', 'show', pid)['project']

    def download():
        with page.expect_download() as event:
            click('↓ 回归报告 · 2 项通过')
        check(event.value.suggested_filename == FILE, 'lost the original filename')
        check(Path(event.value.path()).read_bytes() == DATA, 'download content changed')

    with server(binary, home, inspect=True) as url:
        session.url = url
        origin = url.split('/api/board')[0]
        root = session.post('checkout', ISSUE, '--label', 'priority=P1', profile='qa')
        page.goto(origin)
        page.locator('nav footer summary').click()
        page.locator('nav input[name=profile]').fill('dev')
        page.locator('nav button[value=profile]').click()
        expect(page.locator('nav footer summary')).to_contain_text('dev')
        page.locator('nav a[href="/projects"]').click()
        fill('Project name', PROJECT)
        fill('Description', '上线前核对下单流程，集中保存缺陷讨论、复现步骤和回归报告。')
        fill('Project instructions', '先读验收清单，在原帖回复修复结果。\n两项回归都通过后，把报告移交给发布负责人。')
        capture('01-create')
        click('create project')
        expect(main.locator('h1')).to_have_text(PROJECT)
        pid = urlsplit(page.url).path.split('/')[-1]
        click('pin')
        expect(main.get_by_role('button', name='unpin')).to_be_visible()
        click('＋ note')
        fill('Name', '验收清单')
        fill('Content', '① 弱网下双击提交，只生成一张订单。\n② 断网重试，沿用第一次提交的订单号。')
        click('add resource')
        expect(main.locator('article.project-entry')).to_contain_text('沿用第一次提交的订单号')
        click('＋ rule')
        fill('Name', '结账代码变更')
        fill('Content', '修改提交逻辑时，补充重复请求的回归用例。')
        fill('Path patterns · one per line, optional', 'src/checkout/**')
        click('add resource')
        expect(main).to_contain_text('src/checkout/**')
        session.run('projects', 'add', pid, '交互说明', '--link', 'https://example.org/checkout')
        dest = session.api('projects', 'create', HANDOFF, '--description',
                           '汇总本次上线的验收材料，供发布负责人核对。')['project']['id']
        project = show(pid)
        check(project['pinned'] and len(project['resources']) == 3, 'project setup')
        check(project['resources'][2]['value'] == 'https://example.org/checkout', 'wrong link')
        print('passed web creation, pin, checklist, rule and CLI link')

        page.locator('nav a[href="/activity"]').click()
        main.locator('.row .body').filter(has_text=ISSUE).click()
        expect(aside.locator('.body')).to_have_text(ISSUE)
        actions.locator('summary').click()
        actions.locator('button[value=make-task]').click()
        expect(task).to_contain_text('ready')
        actions.locator('summary').click()
        actions.get_by_text('add to project', exact=True).click()
        expect(main).to_contain_text('Choose a project for thread #' + root)
        capture('02-attach')
        main.locator('.project-entry').filter(has_text=PROJECT).get_by_text('add thread').click()
        expect(main).to_contain_text(ISSUE)
        check(show(pid)['resources'][-1]['value'] == root, 'wrong root')
        review = session.api('tasks', 'create', 'checkout', REVIEW, '--needs', root,
                             '--for', 'qa')['task']['id']
        session.run('projects', 'add', pid, '回归验收', '--thread', review)
        page.locator('nav a[href="/tasks"]').click()
        main.locator('.row .body').filter(has_text=REVIEW).click()
        expect(task).to_contain_text('waiting')
        expect(task).to_contain_text('needs #' + root)
        expect(task.locator('button[value=task-claim]')).to_have_count(0)
        expect(main.locator('.end small')).to_have_text('● live')
        capture('03-waiting')
        print('passed linking the original issue, task dependency and waiting state')

        task.get_by_text('needs #' + root).click()
        expect(aside.locator('.body')).to_have_text(ISSUE)
        task.locator('button[value=task-claim]').click()
        expect(task).to_contain_text('claimed')
        result = '已复用首次提交的订单号，请 QA 复测。'
        task.locator('input[name=result]').fill(result)
        task.locator('button[value=task-complete]').click()
        expect(task).to_contain_text(result)
        check(session.message(review)['task']['state'] == 'ready', 'QA still waiting')
        reply = '修复已提交。请在弱网和断网两种环境下复测，核对订单号。'
        aside.locator('.composer textarea').fill(reply)
        aside.locator('.send').click()
        expect(aside).to_contain_text(reply)
        check(session.api('read', root)['replies'][0]['by']['profile'] == 'dev', 'wrong profile')
        session.run('tasks', 'claim', review, profile='qa')
        verdict = '两项通过，未发现重复订单。'
        session.run('tasks', 'complete', review, verdict, profile='qa')
        session.run('reply', root, '复测通过。双击只生成一张订单，断网重试也保留了原订单号。', profile='qa')
        page.locator('nav a[href="/tasks"]').click()
        main.locator('.filters summary').click()
        main.locator('.filters input[name=state]').fill('all')
        click('apply')
        main.locator('.row .body').filter(has_text=REVIEW).click()
        expect(main.get_by_text('board.task=completed', exact=True)).to_have_count(2)
        expect(task).to_contain_text(verdict)
        expect(main.locator('.end small')).to_have_text('● live')
        capture('04-review')
        print('passed web claim, completion, dependency release, QA completion and replies')

        page.locator('nav a[href="/projects"]').click()
        main.locator('.project-entry a').filter(has_text=PROJECT).click()
        expect(main).to_contain_text('Resources · 5')
        click('＋ file')
        fill('Display name · optional', '回归报告 · 2 项通过')
        main.locator('input[type=file]:visible').set_input_files(
            dict(name=FILE, mimeType='text/csv', buffer=DATA))
        click('add resource')
        expect(main).to_contain_text('Resources · 6')
        download()
        page.set_viewport_size(dict(width=1440, height=1230))
        main.locator('a[href*="thread="]').filter(has_text=ISSUE).click()
        expect(aside).to_contain_text('复测通过')
        expect(task).to_contain_text('completed')
        expect(task).to_contain_text(result)
        capture('05-project')
        main.locator('a[href*="thread="]').filter(has_text='回归验收').click()
        expect(task).to_contain_text(verdict)
        expect(task).to_contain_text('needs #' + root)
        page.get_by_label('Close thread').click()
        before = show(pid)['resources']
        check([r['kind'] for r in before] == ['note', 'rule', 'link', 'thread', 'thread', 'attachment'],
              'resource order changed')
        print('passed attachment round trip and both task results in the project')

        page.set_viewport_size(dict(width=1180, height=700))
        main.locator('article').filter(has_text='回归报告').get_by_text('move', exact=True).click()
        picker = main.locator('#move-resource')
        picker.get_by_role('radio', name=HANDOFF + ' ' + dest).check()
        picker.get_by_role('button', name='move resource').scroll_into_view_if_needed()
        capture('06-move')
        click('move resource')
        expect(main.locator('h1')).to_have_text(HANDOFF)
        expect(main).to_contain_text('Resources · 1')
        check(show(pid)['resources'] == before[:-1], 'other resources affected')
        check(show(dest)['resources'] == before[-1:], 'reference changed')
        click('← all projects')
        main.locator('.project-entry a').filter(has_text=PROJECT).click()
        click('archive project')
        expect(main).to_contain_text('Archived · resources are read-only')
        expect(main.get_by_text('＋ note', exact=True)).to_have_count(0)
        click('← all projects')
        expect(main).not_to_contain_text(PROJECT)
        print('passed report handoff and read-only archive')

    with server(binary, home, inspect=True) as url:
        session.url = url
        page.set_viewport_size(dict(width=390, height=844))
        page.emulate_media(color_scheme='dark')
        page.goto(url.split('/api/board')[0] + '/projects')
        click('all')
        expect(main.locator('.project-entry')).to_have_count(2)
        search = main.get_by_role('searchbox', name='Search projects')
        # The archived project's description also contains the shorter term.
        search.fill('回归报告')
        click('search')
        expect(main.locator('.project-entry')).to_have_count(2)
        search.fill('回归报告 · 2 项通过')
        click('search')
        expect(main.locator('.project-entry')).to_have_count(1)
        main.locator('.project-entry a').filter(has_text=HANDOFF).click()
        expect(main).to_contain_text('回归报告')
        download()
        capture('07-mobile')
        click('← all projects')
        click('archived')
        main.locator('.project-entry a').filter(has_text=PROJECT).click()
        click('restore project')
        expect(main).to_contain_text('Resources · 5')
        restored = show(pid)
        check(not restored['archived'] and restored['resources'] == before[:-1], 'restore failed')
        check(show(dest)['resources'] == before[-1:], 'report missing after restart')
        for mid, expected in [(root, result), (review, verdict)]:
            state = session.message(mid)['task']
            check(state['state'] == 'completed' and state['result'] == expected, 'lost task result')
        check(len(session.api('read', root)['replies']) == 2, 'lost replies')
        print('passed SQLite restart, mobile search, download, restore and CLI readback')
    check(not errors, 'page errors: ' + '; '.join(errors))
    page.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('binary', type=Path)
    parser.add_argument('--browser', type=Path, help='Local Chromium executable')
    parser.add_argument('--screenshots', type=Path, help='Save seven PNGs to this directory')
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    # Use a synthetic local account in the screenshots.
    os.environ.update(USER='demo', USERNAME='demo')
    with scratch() as folder, sync_playwright() as pw:
        browser = pw.chromium.launch(executable_path=args.browser.resolve() if args.browser else None)
        try:
            print('Chromium', browser.version)
            exercise(browser, args.binary, Path(folder), args.screenshots)
        finally:
            browser.close()


if __name__ == '__main__':
    main()
