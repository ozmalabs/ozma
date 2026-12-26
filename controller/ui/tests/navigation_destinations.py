"""Offline route regression. Run with Python Playwright and installed UI dependencies.

Mount the actual route tree, shell, sidebar and link producers. Other lazy pages
report the requested module so a redirect to Dashboard cannot pass on URL alone.
"""
import json
import os
from pathlib import Path
import subprocess

from playwright.sync_api import sync_playwright


UI = Path(__file__).resolve().parents[1]
SRC = Path(os.environ.get('UI_SOURCE', UI / 'src'))
MODULES = Path(os.environ.get('UI_MODULES', UI / 'node_modules'))
ORIGIN = 'https://controller.invalid'
DESTINATIONS = {
    'Dashboard': ('', 'Dashboard'), 'Set up Ozma': ('/setup', 'SetupPage'),
    'Help': ('/help', 'HelpPage'), 'Nodes': ('/nodes', 'Nodes'),
    'Remote Apps': ('/apps', 'RemoteAppsPage'), 'Scenarios': ('/scenarios', 'Scenarios'),
    'Streaming': ('/streaming', 'Streaming'), 'Media': ('/media', 'MediaPage'),
    'Streams & Cameras': ('/streams', 'StreamsPage'), 'Audio': ('/audio', 'Audio'),
    'RGB': ('/rgb', 'RGB'), 'Controls': ('/controls', 'Controls'), 'Settings': ('/settings', 'Settings'),
}


def sources():
    # In-memory JSX loader; no application build or server required.
    files = ['App', 'auth/AuthContext', 'auth/LoginPage', 'layouts/AppLayout', 'components/Sidebar',
             'components/TopBar', 'components/Button', 'pages/Dashboard',
             'pages/HelpPage', 'pages/Settings', 'pages/RemoteAppsPage']
    script = '''
      const ts = require(process.argv[1]), fs = require('node:fs');
      const modules = {};
      for (const file of process.argv.slice(2)) {
        const source = fs.readFileSync(file,'utf8').replaceAll('import.meta.env.VITE_API_BASE', 'undefined');
        const out = ts.transpileModule(source, {fileName:file,reportDiagnostics:true,
          compilerOptions:{target:ts.ScriptTarget.ES2022,module:ts.ModuleKind.CommonJS,jsx:ts.JsxEmit.ReactJSX,esModuleInterop:true}});
        if (out.diagnostics.length) throw Error(out.diagnostics.map(d=>d.messageText));
        modules[require('node:path').basename(file,'.tsx')] = out.outputText;
      }
      process.stdout.write(JSON.stringify(modules));
    '''
    code = json.loads(subprocess.check_output(['node', '-e', script, MODULES / 'typescript',
                                               *(SRC / f'{f}.tsx' for f in files)]))
    for name in [*(name for _, name in DESTINATIONS.values()), 'NodeDetail', 'RemoteAppWindowPage']:
        assert (SRC / 'pages' / f'{name}.tsx').is_file(), name
    for package in ['cookie', 'set-cookie-parser', 'react-router', 'react-router-dom']:
        directory = MODULES / package
        entry = directory / json.loads((directory / 'package.json').read_text())['main']
        code[package] = entry.read_text()
        if package == 'react-router':
            code['react-router/dom'] = (entry.parent / 'dom-export.js').read_text()
            for chunk in entry.parent.glob('chunk-*.js'):
                code['./' + chunk.name] = chunk.read_text()
    return code


MOUNT = r'''code => {
  const jsx = (tag, props, key) => React.createElement(tag, {...props,key});
  const noop = () => {};
  const store = {nodes:[], scenarios:[], setNodes:noop,setScenarios:noop,setActiveNodeId:noop};
  const reply = data => Response.json(data);
  const frame = (app_id, ids) => reply({app_id,graph:{nodes:ids.map(window_id=>({kind:'window',window_id,title:'Panel '+window_id}))}});
  window.opened = [];
  window.open = url => { opened.push(new URL(url,location.href).pathname); return {}; };
  Object.defineProperty(window,'getScreenDetails',{value:undefined});
  window.BroadcastChannel = undefined;
  window.fetch = async path => {
    if (path === '/api/v1/users/me') return reply({auth_enabled:!!window.protectedMode});
    if (path === '/api/v1/connect/status') return reply({authenticated:false});
    if (path === '/api/v1/apps') return reply({apps:['old','new','..','empty','mismatch'].map(app_id=>({app_id,name:app_id}))});
    if (path === '/api/v1/apps/old/remote-display-ir') return new Promise(resolve=>window.late=()=>resolve(frame('old',['obsolete'])));
    if (path === '/api/v1/apps/new/remote-display-ir') return frame('new',['main ?#','..','','.','  ','%2F','side']);
    if (path === '/api/v1/apps/empty/remote-display-ir') return frame('empty',[]);
    if (path === '/api/v1/apps/mismatch/remote-display-ir') return frame('other',['obsolete']);
    throw Error('unexpected request: '+path);
  };
  const modules = {react:React,'react-dom':ReactDOM,'react/jsx-runtime':{jsx,jsxs:jsx,Fragment:React.Fragment},
    './tokenStorage':{getToken:()=>null,clearToken:noop,stopExpiryWatcher:noop},
    '../components/NodeCard':()=>null,
    '../store/ozmaStore':{useOzmaStore:select=>select(store)},'../ws/useWebSocket':{useWebSocket:noop},
    '../graphql/queries':{gqlFetch:async()=>store},'./SetupRecovery':{CheckOriginalComputer:()=>null},
    '../api/client':{apiFetch:window.fetch}};
  function load(id) {
    if (modules[id]) return modules[id];
    const page = id.startsWith('./pages/');
    const key = id in code ? id : id.split('/').pop();
    const mod = {exports:{}};
    if (key in code) new Function('module','exports','require','process',code[key])(mod,mod.exports,load,{env:{NODE_ENV:'development'}});
    else if (!page) throw Error('missing module '+id);
    if (page) {
      if (!('__esModule' in mod.exports)) mod.exports.__esModule=true;
      const Component = mod.exports.default;
      mod.exports.default = () => React.createElement('div',{'data-screen':key}, Component ? React.createElement(Component) : JSON.stringify(load('react-router-dom').useParams()));
    }
    if (key==='AuthContext') modules['./AuthContext']=modules['../auth/AuthContext']=modules['./auth/AuthContext']=mod.exports;
    return modules[id]=mod.exports;
  }
  const root = ReactDOM.createRoot(document.querySelector('#root'));
  window.mount = key => root.render(React.createElement(load('App').default,{key}));
  mount(0);
}'''


def activate(link, keyboard):
    if keyboard:
        link.focus()
        link.press('Enter')
    else:
        link.click()


def screen(page, path, name):
    page.locator(f'[data-screen="{name}"]').wait_for()
    assert page.url == ORIGIN + '/ui' + path, page.url


def run(browser):
    code = sources()
    errors = []
    page = browser.new_page(service_workers='block')
    page.set_default_timeout(4000)
    page.on('pageerror', lambda e: (print(str(e), flush=True), errors.append(str(e))))
    page.route('**/*', lambda route: route.fulfill(content_type='text/html', body='<div id="root"></div>')
               if route.request.url == ORIGIN + '/ui/help' else route.abort())
    page.goto(ORIGIN + '/ui/help')
    page.context.set_offline(True)
    for pkg in ('react', 'react-dom'):
        page.add_script_tag(path=MODULES / pkg / 'umd' / f'{pkg}.development.js')
    page.evaluate(MOUNT, code)
    nav = page.locator('nav').first
    nav.wait_for()
    actual = nav.locator('a').evaluate_all('els=>els.map(e=>[e.textContent,e.pathname])')
    print(actual, flush=True)
    assert len(actual) == len(DESTINATIONS) and dict(actual) == {
        label: '/ui' + path for label, (path, _) in DESTINATIONS.items()}
    assert 'Routing Graph (unavailable)' in nav.inner_text()
    for keyboard in (False, True):
        for label, (path, name) in DESTINATIONS.items():
            origin = 'Media' if label == 'Help' else 'Help'
            if page.url != ORIGIN + '/ui' + DESTINATIONS[origin][0]:
                activate(nav.get_by_role('link', name=origin, exact=True), keyboard)
            screen(page, *DESTINATIONS[origin])
            link = nav.get_by_role('link', name=label, exact=True)
            activate(link, keyboard)
            screen(page, path, name)
            assert link.get_attribute('aria-current') == 'page'
            if label in ('Dashboard','Help'):
                activate(page.locator('main a[href="/ui/setup"]'), keyboard)
                screen(page, '/setup', 'SetupPage')
                page.go_back()
                screen(page, path, name)
            page.go_back()
            screen(page, *DESTINATIONS[origin])
        print('PASS', 'keyboard' if keyboard else 'pointer', '13 destinations, setup shortcuts and Back', flush=True)

    def visit(path):
        page.evaluate('p=>{history.pushState({}, "", p);dispatchEvent(new PopStateEvent("popstate"))}', path)

    visit('/ui/routing-graph')
    page.get_by_role('heading', name='Routing Graph is unavailable').wait_for()
    page.get_by_role('link', name='Help and setup guide').click()
    screen(page, '/help', 'HelpPage')
    visit('/ui/nodes/example%20node')
    screen(page, '/nodes/example%20node', 'NodeDetail')
    assert json.loads(page.locator('[data-screen]').inner_text()) == {'id':'example node'}
    visit('/ui/settings')
    screen(page, '/settings', 'Settings')
    page.locator('main a[href="/metrics"]').wait_for()
    assert page.locator('main a[href="/docs"]').count() == 1
    assert page.locator('main a[href="/graphql"]').count() == 0
    page.evaluate('window.protectedMode=true')
    visit('/ui/help')
    screen(page, '/help', 'HelpPage')
    visit('/ui/settings')
    page.get_by_text('Use an authorized monitoring client', exact=False).wait_for()
    assert page.locator('main a[href="/metrics"]').count() == 0
    visit('/ui/apps')
    screen(page, '/apps', 'RemoteAppsPage')
    button = lambda label: page.locator('main').get_by_role('button', name=label, exact=True)
    assert page.locator('main button').filter(has_text='..').count() == 0
    page.locator('main button').filter(has_text='old').click()
    page.locator('main button').filter(has_text='new').click()
    page.get_by_text('Panel side', exact=True).wait_for()
    page.evaluate('late()')
    page.evaluate('()=>new Promise(r=>requestAnimationFrame(()=>requestAnimationFrame(()=>r())))')
    assert button('Open window').count() == 2
    activate(button('Open window').first, True)
    activate(button('Open all windows'), False)
    paths = page.evaluate('opened')
    first = '/ui/apps/new/windows/main%20%3F%23'
    assert paths == [first, first, '/ui/apps/new/windows/side'], paths
    for path in set(paths):
        visit(path)
        screen(page, path[3:], 'RemoteAppWindowPage')
        assert json.loads(page.locator('[data-screen]').inner_text()) == {
            'appId':'new', 'windowId':'main ?#' if path == first else 'side'}
        page.go_back()
        screen(page, '/apps', 'RemoteAppsPage')
    page.locator('main button').filter(has_text='empty').click()
    page.get_by_text('No windows are available for this app.').wait_for()
    assert not button('Open all windows').count()
    page.locator('main button').filter(has_text='mismatch').click()
    page.get_by_role('alert').wait_for()
    assert not button('Open window').count() and not button('Open all windows').count()
    page.get_by_role('button', name='Logout').click()
    page.get_by_role('heading', name='Ozma Controller').wait_for()
    assert page.url == ORIGIN + '/ui/login'
    for i, path in enumerate(['/ui/setup','/ui/routing-graph',first], 1):
        page.evaluate('([path,i])=>{history.pushState({},"",path);mount(i)}', [path,i])
        page.wait_for_url(ORIGIN + '/ui/login')
        assert page.evaluate('history.state.usr.from.pathname') == path[3:]
        assert not page.locator('[data-screen]').count()
    assert not errors, errors
    print('PASS unavailable, settings modes, node, window parameters, stale/mismatched frames, empty state, logout and protected returns')


if __name__ == '__main__':
    with sync_playwright() as pw:
        browser = pw.firefox.launch(headless=True, firefox_user_prefs={
            'network.captive-portal-service.enabled': False, 'network.connectivity-service.enabled': False})
        run(browser)
        browser.close()
