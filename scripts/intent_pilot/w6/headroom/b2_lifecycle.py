#!/usr/bin/env python3
"""I0 B2 controls: protected eligibility and real freeze/discard/restore.

Launches real Chromium through system python3 Playwright in a normal headed
window, then uses its browser DevTools endpoint for tab targeting and
chrome://discards lifecycle actions. The W6 fixture is served with an injected
instrumentation script that records page lifecycle events and a dirty-edit
state in tab-scoped sessionStorage plus a small sanitized localStorage trace.

Verified here:
  * B2 classification retains protected (dirty edit) and unknown pages, records
    their cost, and never closes/evicts them.
  * A hidden eligible fixture tab freezes and resumes without a reload or
    request replay, with real freeze/resume events.
  * The same tab is really discarded by Chromium and restored with
    document.wasDiscarded=true, a new load, fresh view state, no replay of the
    older/events gestures, and no POST.

Run headed under Xvfb:
    xvfb-run -a /usr/bin/python3 b2_lifecycle.py --headed \
      --executable "$HOME/.cache/ms-playwright/chromium-1255/chrome-linux64/chrome" \
      --output results/b2-lifecycle.json
"""

import sys
sys.dont_write_bytecode = True

import argparse
import json
import os
import platform
import socket
import threading
import time
import urllib.request
from datetime import datetime, timezone
from importlib.metadata import PackageNotFoundError, version as package_version
from pathlib import Path
from urllib.parse import urlsplit

import psutil
import websocket
from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent
PARENT = HERE.parent.parent
for entry in (str(HERE), str(PARENT)):
    if entry not in sys.path:
        sys.path.insert(0, entry)

from fixture import FixtureHandler, make_server  # noqa: E402
from metrics import sanitize_path  # noqa: E402
from policy import classify_page, describe_eligibility, origin_of  # noqa: E402
from sampling import find_chromium_root, sample_tree  # noqa: E402

DEFAULT_EXECUTABLE = (
    Path.home() / '.cache/ms-playwright/chromium-1255/chrome-linux64/chrome'
)
FIXTURE_TITLE = 'Ozma W6 synthetic channel fixture'
PROTECTED_TITLE = 'Protected W6 fixture'
UNKNOWN_TITLE = 'Unknown page'
INSTRUMENTATION_KEY = '__b2_headroom_instrumentation_v1'
INSTRUMENTATION = r'''<script>
(() => {
  const KEY = '__b2_headroom_instrumentation_v1';
  let log = [];
  try { log = JSON.parse(localStorage.getItem(KEY) || '[]'); } catch (e) {}
  let tabId = null;
  try { tabId = sessionStorage.getItem('__b2_tab_id'); } catch (e) {}
  if (!tabId) {
    tabId = Math.random().toString(36).slice(2, 10);
    try { sessionStorage.setItem('__b2_tab_id', tabId); } catch (e) {}
  }
  const state = {
    tabId,
    search: location.search,
    loadAt: Date.now(),
    loadId: Math.random().toString(36).slice(2, 10),
    wasDiscarded: document.wasDiscarded === true,
    draftDirty: false,
    events: [],
  };
  window.__b2_state = state;
  const record = (name, detail) => {
    const row = {
      tabId: state.tabId,
      search: state.search,
      loadId: state.loadId,
      name,
      t: Math.round(performance.now()),
      at: Date.now(),
      visibility: document.visibilityState,
      detail: detail || {},
    };
    state.events.push(row);
    log.push(row);
    try { localStorage.setItem(KEY, JSON.stringify(log.slice(-500))); } catch (e) {}
  };
  window.__b2_log = () => {
    try { return JSON.parse(localStorage.getItem(KEY) || '[]'); } catch (e) { return log; }
  };
  record('init', {
    wasDiscarded: state.wasDiscarded,
    readyState: document.readyState,
    path: location.pathname,
  });
  for (const eventName of ['freeze', 'resume', 'visibilitychange']) {
    document.addEventListener(eventName, (event) => {
      record(eventName, {persisted: event.persisted === true});
    });
  }
  for (const eventName of ['pagehide', 'pageshow', 'beforeunload']) {
    window.addEventListener(eventName, (event) => {
      record(eventName, {persisted: event.persisted === true});
    });
  }
  document.addEventListener('input', (event) => {
    const target = event.target;
    if (target && target.matches && target.matches('input, textarea, [contenteditable="true"]')) {
      state.draftDirty = Boolean(target.value || target.textContent);
      record('dirty-edit', {tag: target.tagName, nonEmpty: state.draftDirty});
    }
  }, true);
})();
</script>'''


class InstrumentedFixtureHandler(FixtureHandler):
    def _send(self, status, body, content_type):
        if status == 200 and content_type.startswith('text/html') and isinstance(body, str):
            body = body.replace('</body>', INSTRUMENTATION + '</body>')
        super()._send(status, body, content_type)

    def do_POST(self):  # recorded so replay/no-POST checks are server-side
        self.server.record('POST ' + urlsplit(self.path).path)
        self.send_error(405)


class RawCDP:
    def __init__(self, url):
        self.ws = websocket.create_connection(url, timeout=20)
        self.next_id = 0

    def send(self, method, params=None, session=None):
        self.next_id += 1
        request_id = self.next_id
        message = {'id': request_id, 'method': method, 'params': params or {}}
        if session:
            message['sessionId'] = session
        self.ws.send(json.dumps(message))
        while True:
            reply = json.loads(self.ws.recv())
            if reply.get('id') == request_id:
                if 'error' in reply:
                    raise RuntimeError(f'{method}: {reply["error"]}')
                return reply.get('result', {})

    def eval(self, session, expression):
        expression = expression.strip()
        if expression.startswith('() =>') or (
                expression.startswith('(') and '=>' in expression.split('\n')[0]):
            expression = f'({expression})()'
        result = self.send('Runtime.evaluate', {
            'expression': expression,
            'returnByValue': True,
            'awaitPromise': True,
        }, session=session)
        if 'exceptionDetails' in result:
            raise RuntimeError(f'evaluate failed: {result["exceptionDetails"]}')
        return result.get('result', {}).get('value')

    def close(self):
        try:
            self.ws.close()
        except Exception:
            pass


def _free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(('127.0.0.1', 0))
        return sock.getsockname()[1]


def _fixture_url(server):
    host, port = server.server_address[:2]
    if host in ('0.0.0.0', '', '::'):
        host = '127.0.0.1'
    return f'http://{host}:{port}/'


def _page_targets(cdp):
    return [
        target for target in cdp.send('Target.getTargets')['targetInfos']
        if target['type'] == 'page'
    ]


def _attach(cdp, target_id, enable=True):
    session = cdp.send('Target.attachToTarget', {
        'targetId': target_id, 'flatten': True})['sessionId']
    if enable:
        cdp.send('Page.enable', {}, session=session)
        cdp.send('Runtime.enable', {}, session=session)
    return session


def _wait_until(predicate, timeout=10.0, interval=0.1, message='condition timed out'):
    deadline = time.monotonic() + timeout
    last = None
    while time.monotonic() < deadline:
        try:
            last = predicate()
            if last:
                return last
        except Exception as exc:  # navigation can transiently invalidate eval
            last = exc
        time.sleep(interval)
    raise RuntimeError(f'{message} (last={last!r})')


def _discards_rows(cdp, session):
    return cdp.eval(session, """() => {
      const main = document.querySelector('discards-main')?.shadowRoot;
      const tab = main?.querySelector('discards-tab')?.shadowRoot;
      return [...(tab?.querySelectorAll('#tab-discards-info-table-body tr') || [])].map((row) => ({
        title: row.querySelector('.title-cell')?.textContent.trim() || '',
        cells: [...row.children].map((cell) => cell.textContent.trim().replace(/\\s+/g, ' ')),
      }));
    }""")


def _row_for(cdp, session, title):
    for row in _discards_rows(cdp, session):
        if row['title'] == title:
            return row
    return None


def _row_state(cdp, session, title):
    row = _row_for(cdp, session, title)
    if not row:
        return None
    cells = row['cells']
    return {
        'title': row['title'],
        'visibility': cells[4] if len(cells) > 4 else None,
        'loading_state': cells[5] if len(cells) > 5 else None,
        'lifecycle_state': cells[6] if len(cells) > 6 else None,
        'reason': cells[7] if len(cells) > 7 else None,
        'actions': cells[-1] if cells else None,
    }


def _discards_action(cdp, session, title, action_name):
    titles = [row['title'] for row in _discards_rows(cdp, session)
              if title in row['title']]
    script = """() => {
      const title = %s, wanted = %s;
      const main = document.querySelector('discards-main')?.shadowRoot;
      const tab = main?.querySelector('discards-tab')?.shadowRoot;
      const rows = [...(tab?.querySelectorAll('#tab-discards-info-table-body tr') || [])];
      const row = rows.find((r) => (r.querySelector('.title-cell')?.textContent.trim() || '') === title);
      if (!row) return {ok: false, why: 'no row'};
      const links = [...row.querySelectorAll('.actions-cell [is="action-link"]')];
      const states = links.map((e) => ({
        name: e.textContent.trim().replace(/^\\[|\\]$/g, ''),
        disabled: e.hasAttribute('disabled'),
      }));
      const link = links.find((e) => e.textContent.trim().replace(/^\\[|\\]$/g, '') === wanted);
      if (!link || link.hasAttribute('disabled')) {
        return {ok: false, why: 'disabled or missing', states};
      }
      link.click();
      return {ok: true, states};
    }""" % (json.dumps(title), json.dumps(action_name))
    result = cdp.eval(session, script)
    result['matching_titles'] = titles
    return result


def _requests_snapshot(server):
    with server._requests_lock:
        return list(server.requests)


def _package_version(name):
    try:
        return package_version(name)
    except PackageNotFoundError:
        return 'unknown'


def _fixture_view_summary(cdp, session):
    return cdp.eval(session, """() => {
      const rows = [...document.querySelectorAll('#rows > [data-id]')].map((row) => ({
        id: Number(row.dataset.id),
        revision: Number(row.dataset.revision),
        text: row.querySelector('.text')?.textContent || '',
      }));
      const state = window.__b2_state || {};
      return {
        rows,
        status: document.querySelector('#status')?.textContent || '',
        loadId: state.loadId,
        loadAt: state.loadAt,
        wasDiscarded: document.wasDiscarded === true,
        draftDirty: state.draftDirty === true,
        visibility: document.visibilityState,
      };
    }""")


def run_probe(args):
    executable = args.executable
    if executable is None and DEFAULT_EXECUTABLE.exists():
        executable = str(DEFAULT_EXECUTABLE)
    server = make_server()
    server.RequestHandlerClass = InstrumentedFixtureHandler
    thread = threading.Thread(target=server.serve_forever, name='b2-fixture', daemon=True)
    thread.start()
    fixture_url = _fixture_url(server)
    fixture_origin = origin_of(fixture_url)
    approved_origins = {fixture_origin}
    port = _free_port()
    run_started = time.monotonic()
    result = {
        'probe': 'i0-b2-lifecycle',
        'timestamp_utc': datetime.now(timezone.utc).isoformat(),
        'engine': 'chromium',
        'executable': sanitize_path(executable),
        'executable_basename': Path(executable).name if executable else None,
        'headed': args.headed,
        'headless': not args.headed,
        'display': os.environ.get('DISPLAY'),
        'platform': platform.platform(),
        'python_version': platform.python_version(),
        'playwright_version': _package_version('playwright'),
        'psutil_version': psutil.__version__,
        'fixture_url_sanitized': fixture_url.replace(str(server.server_port), '<port>'),
        'fixture_origin_sanitized': fixture_origin.replace(str(server.server_port), '<port>'),
        'instrumentation_key': INSTRUMENTATION_KEY,
        'memory_samples': [],
        'stages': {},
        'checks': {},
    }
    memory_by_stage = {}

    def take_memory(stage):
        sample = sample_tree(root_pid)
        sample['stage'] = stage
        sample['elapsed_seconds'] = round(time.monotonic() - run_started, 3)
        result['memory_samples'].append(sample)
        memory_by_stage[stage] = sample
        return sample

    checks = result['checks']
    try:
        with sync_playwright() as pw:
            browser = pw.chromium.launch(
                executable_path=executable,
                headless=not args.headed,
                ignore_default_args=['--no-startup-window'],
                args=['--no-sandbox', f'--remote-debugging-port={port}',
                      '--window-size=1200,800'],
            )
            result['browser_version'] = browser.version
            try:
                def devtools_version():
                    with urllib.request.urlopen(
                            f'http://127.0.0.1:{port}/json/version',
                            timeout=0.5) as response:
                        return json.loads(response.read().decode())
                version_info = _wait_until(
                    devtools_version, timeout=10, interval=0.2,
                    message='Chromium DevTools endpoint did not start')
                cdp = RawCDP(version_info['webSocketDebuggerUrl'])
                try:
                    root_pid = find_chromium_root()
                    initial_targets = _page_targets(cdp)
                    fixture_target = cdp.send('Target.createTarget', {
                        'url': fixture_url, 'newWindow': False})['targetId']
                    for target in initial_targets:
                        try:
                            cdp.send('Target.closeTarget', {'targetId': target['targetId']})
                        except Exception:
                            pass
                    _wait_until(
                        lambda: any(req.startswith('/history?channel=a')
                                    for req in _requests_snapshot(server)),
                        timeout=10, message='fixture history did not load')
                    discards_target = cdp.send('Target.createTarget', {
                        'url': 'chrome://chrome-urls/', 'newWindow': False})['targetId']
                    discards_session = _attach(cdp, discards_target)
                    _wait_until(
                        lambda: cdp.eval(discards_session,
                            "() => !!document.querySelector('chrome-urls-app')?.shadowRoot?.querySelector('cr-button')"),
                        timeout=10, message='chrome://chrome-urls did not render')
                    enabled = cdp.eval(discards_session, """() => {
                      const app = document.querySelector('chrome-urls-app')?.shadowRoot;
                      const button = app?.querySelector('cr-button');
                      if (!button) return null;
                      const before = button.textContent.trim();
                      button.click();
                      return before;
                    }""")
                    result['debug_pages_enabled_from'] = enabled
                    time.sleep(0.6)
                    cdp.send('Page.navigate', {'url': 'chrome://discards/'},
                             session=discards_session)
                    _wait_until(
                        lambda: cdp.eval(discards_session, 'document.title') == 'Discards'
                        and _row_for(cdp, discards_session, FIXTURE_TITLE),
                        timeout=10, message='chrome://discards did not list fixture tab')
                    cdp.send('Target.activateTarget', {'targetId': discards_target})
                    time.sleep(0.4)
                    take_memory('baseline_fixture_and_shell')

                    # --- B2 protected and unknown retained pages -----------
                    protected_url = fixture_url + '?protected=1'
                    protected_target = cdp.send('Target.createTarget', {
                        'url': protected_url, 'newWindow': False})['targetId']
                    cdp.send('Target.activateTarget', {'targetId': protected_target})
                    protected_session = _attach(cdp, protected_target)
                    _wait_until(
                        lambda: cdp.eval(protected_session,
                            "() => document.querySelectorAll('#rows [data-id]').length >= 2"),
                        timeout=10, message='protected fixture tab did not load')
                    cdp.eval(protected_session, """() => {
                      document.title = %s;
                      const input = document.createElement('input');
                      input.id = 'b2-draft';
                      input.setAttribute('aria-label', 'Unsaved draft');
                      document.body.appendChild(input);
                      input.focus();
                      return true;
                    }""" % json.dumps(PROTECTED_TITLE))
                    cdp.send('Input.insertText', {'text': 'unsent draft'},
                             session=protected_session)
                    protected_state = cdp.eval(protected_session, """() => ({
                      loadId: window.__b2_state?.loadId,
                      loadAt: window.__b2_state?.loadAt,
                      draftDirty: window.__b2_state?.draftDirty === true,
                      draftValue: document.querySelector('#b2-draft')?.value || '',
                      events: window.__b2_state?.events?.map((event) => event.name) || [],
                    })""")
                    cdp.send('Target.detachFromTarget',
                             {'sessionId': protected_session})
                    time.sleep(0.4)
                    take_memory('after_protected_retained')

                    unknown_target = cdp.send('Target.createTarget', {
                        'url': 'data:text/html,<title>Unknown page</title><body>unknown page retained</body>',
                        'newWindow': False})['targetId']
                    time.sleep(0.4)
                    take_memory('after_unknown_retained')
                    cdp.send('Target.activateTarget', {'targetId': discards_target})
                    time.sleep(0.5)

                    protected_classification = describe_eligibility(
                        origin_of(protected_url), approved_origins,
                        role='foreground', dirty_edit=protected_state['draftDirty'])
                    unknown_classification = describe_eligibility(
                        origin_of('data:text/html,unknown'), approved_origins,
                        role='foreground')
                    fixture_classification = describe_eligibility(
                        fixture_origin, approved_origins, role='foreground')
                    background_classification = describe_eligibility(
                        fixture_origin, approved_origins, role='fixed-background')
                    result['b2_eligibility'] = {
                        'fixture_foreground': fixture_classification,
                        'protected_dirty_edit': protected_classification,
                        'unknown_page': unknown_classification,
                        'fixed_background_fixture_origin': background_classification,
                    }
                    checks['b2_fixture_eligible'] = fixture_classification['eligible'] is True
                    checks['b2_protected_ineligible'] = (
                        protected_classification['eligible'] is False
                        and 'dirty-edit' in protected_classification['reasons'])
                    checks['b2_unknown_ineligible'] = (
                        unknown_classification['eligible'] is False
                        and 'unknown-origin' in unknown_classification['reasons'])
                    checks['b2_fixed_background_ineligible'] = (
                        background_classification['eligible'] is False
                        and 'not-foreground' in background_classification['reasons'])
                    checks['protected_draft_recorded'] = (
                        protected_state['draftDirty'] is True
                        and protected_state['draftValue'] == 'unsent draft'
                        and 'dirty-edit' in protected_state['events'])

                    retained = {
                        'protected': {
                            'title': PROTECTED_TITLE,
                            'origin': origin_of(protected_url),
                            'classification': protected_classification,
                            'draft_value': protected_state['draftValue'],
                            'load_id': protected_state['loadId'],
                            'load_at': protected_state['loadAt'],
                            'released': False,
                            'still_present': True,
                            'cost_estimate': {
                                'before_pss_mib': memory_by_stage['baseline_fixture_and_shell']['pss_mib'],
                                'after_pss_mib': memory_by_stage['after_protected_retained']['pss_mib'],
                                'delta_pss_mib': round(
                                    memory_by_stage['after_protected_retained']['pss_mib']
                                    - memory_by_stage['baseline_fixture_and_shell']['pss_mib'], 2),
                            },
                        },
                        'unknown': {
                            'title': UNKNOWN_TITLE,
                            'origin': origin_of('data:text/html,unknown'),
                            'classification': unknown_classification,
                            'released': False,
                            'still_present': True,
                            'cost_estimate': {
                                'before_pss_mib': memory_by_stage['after_protected_retained']['pss_mib'],
                                'after_pss_mib': memory_by_stage['after_unknown_retained']['pss_mib'],
                                'delta_pss_mib': round(
                                    memory_by_stage['after_unknown_retained']['pss_mib']
                                    - memory_by_stage['after_protected_retained']['pss_mib'], 2),
                            },
                        },
                    }

                    # --- Real freeze and resume (no reload, no replay) -----
                    before_freeze_requests = _requests_snapshot(server)
                    take_memory('before_freeze')
                    freeze_action = _discards_action(
                        cdp, discards_session, FIXTURE_TITLE, 'Freeze')
                    if not freeze_action['ok']:
                        raise RuntimeError(f'freeze action failed: {freeze_action}')
                    frozen_state = _wait_until(
                        lambda: (lambda state: state if state and state['lifecycle_state'] == 'frozen' else None)(
                            _row_state(cdp, discards_session, FIXTURE_TITLE)),
                        timeout=5, message='fixture tab did not enter frozen lifecycle')
                    take_memory('frozen')
                    time.sleep(1.0)
                    during_freeze_requests = _requests_snapshot(server)
                    resume_requests_before = _requests_snapshot(server)
                    cdp.send('Target.activateTarget', {'targetId': fixture_target})
                    time.sleep(0.6)
                    cdp.send('Target.activateTarget', {'targetId': discards_target})
                    time.sleep(0.6)
                    resumed_state = _row_state(cdp, discards_session, FIXTURE_TITLE)
                    take_memory('resumed')
                    after_resume_requests = _requests_snapshot(server)
                    result['stages']['freeze'] = {
                        'before_requests': before_freeze_requests,
                        'during_requests': during_freeze_requests,
                        'after_resume_requests': after_resume_requests,
                        'row_when_frozen': frozen_state,
                        'row_after_resume': resumed_state,
                    }
                    checks['real_freeze_observed'] = frozen_state['lifecycle_state'] == 'frozen'
                    checks['freeze_no_requests_replayed'] = (
                        during_freeze_requests == before_freeze_requests
                        and after_resume_requests == resume_requests_before)

                    # --- User gestures before discard (must not replay) ----
                    cdp.send('Target.activateTarget', {'targetId': fixture_target})
                    time.sleep(0.4)
                    fixture_session = _attach(cdp, fixture_target)
                    before_actions_view = _fixture_view_summary(cdp, fixture_session)
                    cdp.eval(fixture_session,
                             "() => { document.querySelector('#older').click(); return true; }")
                    _wait_until(
                        lambda: cdp.eval(fixture_session,
                            "() => document.querySelectorAll('#rows > [data-id]').length === 4"),
                        timeout=5, message='pagination action did not render')
                    cdp.eval(fixture_session,
                             "() => { document.querySelector('#events').click(); return true; }")
                    _wait_until(
                        lambda: 'sequence 3' in cdp.eval(fixture_session,
                            "() => document.querySelector('#status')?.textContent || ''"),
                        timeout=5, message='events action did not apply')
                    view_before_discard = _fixture_view_summary(cdp, fixture_session)
                    requests_after_actions = _requests_snapshot(server)
                    cdp.send('Target.detachFromTarget', {'sessionId': fixture_session})
                    time.sleep(0.5)
                    cdp.send('Target.activateTarget', {'targetId': discards_target})
                    time.sleep(0.5)
                    row_before_discard = _row_state(cdp, discards_session, FIXTURE_TITLE)
                    take_memory('before_discard')
                    requests_before_discard = _requests_snapshot(server)
                    initial_fixture_target = fixture_target

                    # --- Real discard and restore --------------------------
                    discard_action = _discards_action(
                        cdp, discards_session, FIXTURE_TITLE, 'Urgent Discard')
                    if not discard_action['ok']:
                        raise RuntimeError(f'discard action failed: {discard_action}')
                    discarded_state = _wait_until(
                        lambda: (lambda state: state if state and 'discarded' in (state['lifecycle_state'] or '').lower() else None)(
                            _row_state(cdp, discards_session, FIXTURE_TITLE)),
                        timeout=5, message='fixture tab did not report discarded lifecycle')
                    take_memory('discarded')
                    requests_after_discard = _requests_snapshot(server)
                    checks['real_discard_observed'] = 'discarded' in (discarded_state['lifecycle_state'] or '').lower()
                    checks['discard_no_network'] = requests_after_discard == requests_before_discard

                    load_action = _discards_action(
                        cdp, discards_session, FIXTURE_TITLE, 'Load')
                    if not load_action['ok']:
                        raise RuntimeError(f'restore Load action failed: {load_action}')
                    _wait_until(
                        lambda: sum(1 for req in _requests_snapshot(server)
                                    if req.startswith('/history?channel=a')) >= 2,
                        timeout=10, message='restored fixture did not reload history')
                    restored_target = _wait_until(
                        lambda: next((target['targetId'] for target in _page_targets(cdp)
                                      if target['url'] == fixture_url
                                      and target['targetId'] != initial_fixture_target), None),
                        timeout=10, message='restored fixture target not found')
                    time.sleep(0.5)
                    take_memory('restored')
                    requests_after_restore = _requests_snapshot(server)
                    restored_session = _attach(cdp, restored_target)
                    restored_view = _fixture_view_summary(cdp, restored_session)
                    restored_state = cdp.eval(restored_session, """() => ({
                      state: window.__b2_state || {},
                      log: window.__b2_log ? window.__b2_log() : [],
                    })""")
                    log = restored_state['log']
                    init_entries = [row for row in log if row.get('search') == ''
                                    and row.get('name') == 'init']
                    initial_load_ids = [
                        row['loadId'] for row in init_entries
                        if row.get('detail', {}).get('wasDiscarded') is False]
                    discarded_load_ids = [
                        row['loadId'] for row in init_entries
                        if row.get('detail', {}).get('wasDiscarded') is True]
                    initial_load_id = initial_load_ids[-1] if initial_load_ids else None
                    restored_load_id = restored_view['loadId']
                    initial_events = [row['name'] for row in log
                                      if row.get('search') == ''
                                      and row.get('loadId') == initial_load_id]
                    restored_events = [row['name'] for row in log
                                       if row.get('search') == ''
                                       and row.get('loadId') == restored_load_id]
                    after_restore_new = requests_after_restore[len(requests_before_discard):]
                    old_requests = requests_after_restore[:len(requests_before_discard)]
                    result['stages']['discard_restore'] = {
                        'user_action_requests': [
                            req for req in requests_after_actions
                            if req.startswith('/events') or 'cursor=older' in req],
                        'requests_before_discard': requests_before_discard,
                        'requests_after_discard': requests_after_discard,
                        'requests_after_restore': requests_after_restore,
                        'requests_added_by_restore': after_restore_new,
                        'row_before_discard': row_before_discard,
                        'row_discarded': discarded_state,
                        'row_after_restore': _row_state(
                            cdp, discards_session, FIXTURE_TITLE),
                        'view_before_discard': view_before_discard,
                        'view_restored': restored_view,
                        'initial_load_id': initial_load_id,
                        'restored_load_id': restored_load_id,
                        'initial_load_events': initial_events,
                        'restored_load_events': restored_events,
                        'old_request_log_preserved': old_requests == requests_before_discard,
                    }
                    checks['restore_was_discarded'] = (
                        restored_view['wasDiscarded'] is True
                        and restored_state['state'].get('wasDiscarded') is True
                        and len(discarded_load_ids) >= 1)
                    checks['real_restore_new_load'] = (
                        restored_view['loadId'] is not None
                        and restored_view['loadId'] != view_before_discard['loadId']
                        and view_before_discard['loadId'] == initial_load_id)
                    checks['freeze_resume_instrumented'] = (
                        'freeze' in initial_events and 'resume' in initial_events)
                    checks['restored_fresh_view_no_gesture_replay'] = [
                        [row['id'], row['revision']] for row in restored_view['rows']
                    ] == [[3, 1], [4, 1]]
                    checks['before_discard_gesture_state_present'] = [
                        [row['id'], row['revision']] for row in view_before_discard['rows']
                    ] == [[1, 1], [2, 1], [3, 2], [5, 1]]
                    checks['restore_no_older_or_events_replay'] = (
                        sum(1 for req in requests_after_restore if 'cursor=older' in req) == 1
                        and sum(1 for req in requests_after_restore if req.startswith('/events')) == 1
                        and not any('cursor=older' in req for req in after_restore_new)
                        and not any(req.startswith('/events') for req in after_restore_new))
                    checks['no_post_anywhere'] = not any(
                        req.startswith('POST') for req in requests_after_restore)
                    checks['restore_only_read_reload'] = (
                        bool(after_restore_new)
                        and any(req.startswith('/history?channel=a') for req in after_restore_new)
                        and all(req.startswith('/') for req in after_restore_new))

                    # --- Retained pages still present and untouched ---------
                    final_targets = {target['targetId']: target for target in _page_targets(cdp)}
                    protected_still_present = protected_target in final_targets
                    unknown_still_present = unknown_target in final_targets
                    protected_session2 = _attach(cdp, protected_target)
                    protected_final = cdp.eval(protected_session2, """() => ({
                      loadId: window.__b2_state?.loadId,
                      loadAt: window.__b2_state?.loadAt,
                      draftDirty: window.__b2_state?.draftDirty === true,
                      draftValue: document.querySelector('#b2-draft')?.value || '',
                      wasDiscarded: document.wasDiscarded === true,
                    })""")
                    retained['protected'].update({
                        'still_present': protected_still_present,
                        'released': False,
                        'final_state': protected_final,
                    })
                    retained['unknown']['still_present'] = unknown_still_present
                    checks['retained_pages_present'] = (
                        protected_still_present and unknown_still_present)
                    checks['retained_protected_untouched'] = (
                        protected_final['loadId'] == protected_state['loadId']
                        and protected_final['draftValue'] == 'unsent draft'
                        and protected_final['draftDirty'] is True
                        and protected_final['wasDiscarded'] is False)
                    result['retained_pages'] = retained
                    result['memory_effects'] = {
                        'baseline_pss_mib': memory_by_stage['baseline_fixture_and_shell']['pss_mib'],
                        'frozen_pss_mib': memory_by_stage['frozen']['pss_mib'],
                        'resumed_pss_mib': memory_by_stage['resumed']['pss_mib'],
                        'before_discard_pss_mib': memory_by_stage['before_discard']['pss_mib'],
                        'discarded_pss_mib': memory_by_stage['discarded']['pss_mib'],
                        'restored_pss_mib': memory_by_stage['restored']['pss_mib'],
                        'discard_pss_drop_mib': round(
                            memory_by_stage['before_discard']['pss_mib']
                            - memory_by_stage['discarded']['pss_mib'], 2),
                        'restore_pss_increase_mib': round(
                            memory_by_stage['restored']['pss_mib']
                            - memory_by_stage['discarded']['pss_mib'], 2),
                        'retained_protected_cost_delta_mib':
                            retained['protected']['cost_estimate']['delta_pss_mib'],
                        'retained_unknown_cost_delta_mib':
                            retained['unknown']['cost_estimate']['delta_pss_mib'],
                    }
                    result['instrumentation_summary'] = {
                        'log_entry_count': len(log),
                        'initial_load_id': initial_load_id,
                        'restored_load_id': restored_load_id,
                        'initial_load_events': initial_events,
                        'restored_load_events': restored_events,
                        'restored_load_id_matches_state': (
                            restored_state['state'].get('loadId') == restored_load_id),
                        'restored_was_discarded_flag': (
                            restored_state['state'].get('wasDiscarded') is True),
                        'initialize_count_for_fixture_tab': len(init_entries),
                    }
                finally:
                    cdp.close()
            finally:
                browser.close()
        result['passed'] = all(checks.values())
        return result
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--executable', help='Chromium executable path; defaults to the aligned chromium-1255 build when present')
    parser.add_argument('--headed', action='store_true',
                        help='run headed (default: headless; use under xvfb-run for headed)')
    parser.add_argument('--output', help='write JSON report to this path as well as stdout')
    args = parser.parse_args(argv)
    result = run_probe(args)
    text = json.dumps(result, indent=2)
    if args.output:
        output = Path(args.output)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(text + '\n', encoding='utf-8')
    print(text)
    return 0 if result['passed'] else 1


if __name__ == '__main__':
    raise SystemExit(main())
