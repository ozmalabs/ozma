import test from 'node:test';
import assert from 'node:assert/strict';
import {mountHdrImage} from './hdr-image.js';

class Element extends EventTarget {
  constructor(tag) {
    super();
    this.tag = tag;
    this.children = [];
  }
  append(child) {
    child.parent = this;
    this.children.push(child);
  }
  remove() {
    this.parent.children = this.parent.children.filter(child => child !== this);
  }
}

function setup() {
  const container = new Element('div');
  const query = Object.assign(new EventTarget(), {matches: false});
  const view = {
    matchMedia(media) {
      assert.equal(media, '(dynamic-range: high)');
      return query;
    },
    CustomEvent: class extends Event {
      constructor(name, {detail}) { super(name); this.detail = detail; }
    },
  };
  container.ownerDocument = {defaultView: view, createElement: tag => new Element(tag)};
  return {container, query, view};
}

const options = {src: 'base.png', hdrSrc: 'bright image.avif', hdrType: 'image/avif', alt: 'Sunset'};

test('native picture owns selection; a query match does not imply a particular decode', () => {
  const {container, query} = setup();
  const {picture, img, status, dispose} = mountHdrImage(container, options);
  assert.equal(container.children[0], picture);
  assert.equal(picture.tag, 'picture');
  assert.deepEqual(picture.children.map(node => node.tag), ['source', 'img']);
  const [source] = picture.children;
  assert.equal(source.media, '(dynamic-range: high)');
  assert.equal(source.type, 'image/avif');
  assert.equal(source.srcset, 'bright%20image.avif');
  assert.equal(img.src, options.src);
  assert.equal(img.alt, options.alt);
  assert.equal(status().state, 'loading');
  const changes = [];
  picture.addEventListener('hdrimagechange', e => changes.push(e.detail));
  query.matches = true;
  query.dispatchEvent(new Event('change'));
  assert.equal(changes[0].highRangeMatches, true);
  assert.equal(changes[0].currentSrc, null);
  Object.assign(img, {complete: true, naturalWidth: 100, currentSrc: img.src});
  img.dispatchEvent(new Event('load'));
  assert.deepEqual(changes[1], {highRangeMatches: true, currentSrc: 'base.png', state: 'loaded', fallback: false});
  query.matches = false;
  query.dispatchEvent(new Event('change'));
  assert.equal(changes[2].highRangeMatches, false);
  dispose();
  dispose();
  assert.equal(container.children.length, 0);
  query.dispatchEvent(new Event('change'));
  img.dispatchEvent(new Event('load'));
  img.dispatchEvent(new Event('error'));
  assert.equal(changes.length, 3);
});

test('broken alternate is removed once; a failed default remains an error', () => {
  const {container, query} = setup();
  query.matches = true;
  const {picture, img, status} = mountHdrImage(container, options);
  img.currentSrc = 'bright%20image.avif';
  img.dispatchEvent(new Event('error'));
  assert.deepEqual(picture.children, [img]);
  assert.equal(img.src, options.src);
  assert.equal(status().fallback, true);
  Object.assign(img, {complete: true, naturalWidth: 0, currentSrc: ''});
  img.dispatchEvent(new Event('error'));
  assert.equal(status().state, 'error');
});

test('default failure alone does not disable future native selection', () => {
  const {container} = setup();
  const {picture, img, status} = mountHdrImage(container, options);
  img.currentSrc = img.src;
  img.dispatchEvent(new Event('error'));
  assert.equal(picture.children.length, 2);
  assert.equal(status().fallback, false);
});

test('single gain-map URL passes through without a media query API', () => {
  const {container, view} = setup();
  delete view.matchMedia;
  const src = 'gain.jpg?original=1';
  const {picture, img, status, dispose} = mountHdrImage(container, {src});
  assert.deepEqual(picture.children, [img]);
  assert.equal(img.src, src);
  assert.equal(img.alt, '');
  assert.equal(status().highRangeMatches, null);
  dispose();
  assert.throws(() => mountHdrImage(container, {src: ' '}), TypeError);
});
