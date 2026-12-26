const highRange = '(dynamic-range: high)';

// Pass the original file URLs through to the native decoder. For a single
// gain-map image, supply just src and let the browser interpret its metadata.
export function mountHdrImage(container, {src, hdrSrc, hdrType, alt = ''}) {
  if (typeof src !== 'string' || !src.trim()) throw new TypeError('src is required');
  const doc = container.ownerDocument;
  const view = doc.defaultView;
  const query = view?.matchMedia?.(highRange);
  const picture = doc.createElement('picture');
  const img = doc.createElement('img');
  img.alt = alt;
  let source = null;
  if (hdrSrc && hdrSrc !== src) {
    source = doc.createElement('source');
    source.media = highRange;
    if (hdrType) source.type = hdrType;
    // A single width/density-free srcset candidate. Escape ASCII whitespace
    // so a space in a filename doesn't introduce a descriptor.
    source.srcset = hdrSrc.replace(/[\t\n\f\r ]/g, encodeURIComponent);
    picture.append(source);
  }
  picture.append(img);

  let fallback = false;
  let disposed = false;
  function status() {
    return {
      highRangeMatches: query?.matches ?? null,
      currentSrc: img.currentSrc || null,
      state: !img.complete ? 'loading' : img.naturalWidth ? 'loaded' : 'error',
      fallback,
    };
  }
  function notify() {
    picture.dispatchEvent(new view.CustomEvent('hdrimagechange', {detail: status()}));
  }
  function onError() {
    // A selected source that fails to decode doesn't automatically fall
    // through to img.src. Retry once, including when currentSrc is empty.
    if (source && !fallback && (!img.currentSrc || img.currentSrc !== img.src)) {
      fallback = true;
      source.remove();
      img.src = src;
    }
    notify();
  }
  img.addEventListener('load', notify);
  img.addEventListener('error', onError);
  // <picture> handles reselection itself, even without a JS query listener.
  if (query?.addEventListener) query.addEventListener('change', notify);
  else query?.addListener?.(notify);
  img.src = src;
  container.append(picture);

  function dispose() {
    if (disposed) return;
    disposed = true;
    if (query?.removeEventListener) query.removeEventListener('change', notify);
    else query?.removeListener?.(notify);
    img.removeEventListener('load', notify);
    img.removeEventListener('error', onError);
    picture.remove();
  }
  return {picture, img, status, dispose};
}
