// Local VIDAA launcher boundary. Only opaque keys and operator labels leave it.
// sdk is the operation-ui SDK; source is _V_SDK_.biz.source on supported sets.
function iconURL(value) {
  if (typeof value !== 'string') return null;
  const local = value.match(/^(?:file:\/\/\/hisenseUI\/)?var\/local\/storeAppIcon\/([\w-]+(?:\.\w+)?)$/);
  if (local) return `file:///hisenseUI/var/local/storeAppIcon/${local[1]}`;
  if (/^https:\/\/img\.vidaahub\.com\/[\w/-]+\.(png|jpe?g|webp)$/i.test(value)) return value;
  return null;
}

function foreground(source, apps) {
  try {
    const raw = source.getCurrentAppSource();
    const current = typeof raw === 'string' ? JSON.parse(raw) : raw;
    const matches = apps.filter(app => current.appId != null
      ? app.appId === String(current.appId)
      : current.sourceName && current.sourceName === (app.sourceName ?? app.label));
    if (matches.length === 1) return matches[0].key;
  } catch { /* unsupported, unreadable or temporarily unavailable */ }
  return null;
}

async function request(send) {
  try {
    const result = await send();
    if (result === true || result?.success === true) return 'acknowledged';
    if (result === false || result?.success === false) return 'rejected';
    return 'unknown'; // A void APC return is not proof of delivery.
  } catch { return 'unknown'; }
}

/** allowlist: [{key, label, appId, sourceName?}]. Supply a trusted stockHome
 * callback and a synchronous admission check. Call read() on resume/list change
 * and while monitoring foreground. No key interception, retries or queued work.
 */
export function createVidaaCatalog({sdk, source = sdk?.biz?.source, allowlist, stockHome, admitted}) {
  const apps = allowlist.map(({key, label, appId, sourceName}) => {
    if (!key || !label || typeof key !== 'string' || typeof label !== 'string' ||
        typeof appId !== 'string' || !appId.trim()) throw new TypeError('Invalid app binding');
    return {key, label, appId, sourceName};
  });
  for (const field of ['key', 'appId']) {
    if (new Set(apps.map(app => app[field])).size !== apps.length) throw new Error('Duplicate app binding');
  }
  const icons = new Map();
  function list() {
    try {
      const result = sdk.me.req('app-service').getData('getAppList', {sceneCode: 'launcher'}).result;
      return Array.isArray(result) ? result : null;
    } catch { return null; }
  }

  function lookup(rows, appId) {
    const matches = rows?.filter(row => row?.appId != null && String(row.appId) === appId);
    if (matches?.length !== 1) return {present: matches?.length === 0 ? false : null};
    const item = matches[0];
    try {
      const info = sdk.me.req('app-service').getData('getAppInfo', {appId, url: '', checkRange: 1}).result;
      if (info === false || info === null) return {present: true, item, available: false};
      if (info === true || (info && typeof info === 'object' && !Array.isArray(info) &&
          (info.appId == null ? !!info.appName && info.appName === item.appName : String(info.appId) === appId))) {
        return {present: true, available: true, item, detail: info};
      }
    } catch { /* preserve independent list evidence */ }
    return {present: true, item};
  }

  function read() {
    icons.clear();
    const rows = list();
    const entries = apps.map(({key, label, appId}) => {
      const {present, available, item, detail} = lookup(rows, appId);
      const flags = [detail?.installed, item?.installed];
      const installed = flags.includes(false) ? false : flags.includes(true) ? true : null;
      if (available && installed !== false) {
        const urls = [item, detail].flatMap(row =>
          [row.img, row.presetImg, row.icon, row.appIcon, row.image, row.httpIcon,
            row.icon_local_url, row.icon_web_url]).map(iconURL).filter(Boolean);
        icons.set(key, urls.find(url => url.startsWith('file:')) ?? urls[0]);
      }
      return {key, label, present, installed, available: available ?? null};
    });
    return {entries, foreground: foreground(source, apps)};
  }

  // Render into a dedicated container. The local monogram survives offline,
  // invalid URLs and decode failures; a late event cannot clobber a new tile.
  function renderIcon(key, container) {
    const app = apps.find(a => a.key === key);
    container.textContent = app ? Array.from(app.label)[0] : '';
    const url = icons.get(key);
    if (!url) return;
    const img = container.ownerDocument.createElement('img');
    img.alt = app.label;
    img.referrerPolicy = 'no-referrer';
    img.onerror = () => {
      if (container.firstChild === img) container.textContent = Array.from(app.label)[0];
    };
    container.textContent = '';
    container.appendChild(img);
    img.src = url;
  }

  async function launch(key) {
    const app = apps.find(a => a.key === key);
    if (!app || admitted?.(key) !== true) return 'denied';
    const {item, detail} = lookup(list(), app.appId);
    if (!detail || detail.installed === false || item.installed === false) return 'unavailable';
    const pick = field => detail[field] ?? item[field];
    return request(() => sdk.apc.start({
      name: String(pick('appName') ?? app.label), appId: pick('appId'), url: String(pick('url') ?? ''),
      storeType: pick('storeType') ?? pick('openMode') ?? 0,
      startMethod: sdk.apc.CMDMETHOD?.LAUNCHER_RECOMMEND ?? '52',
      typeCode: String(pick('typeCode') ?? '600002'), rateInfo: '',
    }));
  }

  return {read, renderIcon, launch, returnHome: () => request(stockHome)};
}

// Bind once per admitted audience. Dispose on disconnect, revocation or
// audience change so delayed updates from the previous binding are ignored.
export function sensorView(container) {
  let active = true;
  let timer;
  function clear() {
    clearTimeout(timer);
    container.textContent = '';
  }
  clear();
  return {
    update(text, expires) {
      if (!active) return;
      clear();
      const remaining = expires - Date.now();
      if (typeof text === 'string' && Number.isFinite(expires) && remaining > 0) {
        container.textContent = text;
        timer = setTimeout(clear, remaining);
      }
    },
    dispose() {
      if (active) clear();
      active = false;
    },
  };
}
