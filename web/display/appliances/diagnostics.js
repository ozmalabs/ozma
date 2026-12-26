// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
// Classic script so the report also works without modules or BigInt.
(function () {
  'use strict';
  var display = document.getElementById('display');
  var codecs = document.getElementById('codecs');
  var progress = document.getElementById('progress');
  var missing = 'unavailable';
  document.getElementById('back').focus();
  document.addEventListener('keydown', function (event) {
    if ((event.key === 'OK' || event.key === 'Select') && event.target.tagName === 'A') {
      event.preventDefault();
      if (!event.repeat) event.target.click();
    }
  });

  function row(list, label, value) {
    list.appendChild(document.createElement('dt')).textContent = label;
    var output = list.appendChild(document.createElement('dd'));
    output.textContent = value;
    return output;
  }

  function yesNo(value) {
    return typeof value === 'boolean' ? (value ? 'yes' : 'no') : missing;
  }

  function size(w, h) {
    return w && h ? w + ' × ' + h + ' CSS pixels' : missing;
  }

  function mediaFeature(name, choices) {
    if (typeof window.matchMedia !== 'function') return missing;
    for (var i = 0; i < choices.length; i++) {
      if (window.matchMedia('(' + name + ': ' + choices[i] + ')').matches) return choices[i];
    }
    return missing;
  }

  row(display, 'Screen', window.screen ? size(screen.width, screen.height) : missing);
  row(display, 'Viewport', size(window.innerWidth, window.innerHeight));
  row(display, 'Device pixel ratio', window.devicePixelRatio || missing);
  row(display, 'Primary pointer', mediaFeature('pointer', ['fine', 'coarse', 'none']));
  row(display, 'CSS dynamic range', mediaFeature('dynamic-range', ['high', 'standard']));
  row(display, 'Secure context', yesNo(window.isSecureContext));
  row(display, 'WSS', typeof window.WebSocket === 'function' ? 'WebSocket API present; connection untested' : missing);

  var profiles = [
    ['H.264 High', 'avc1.640028'],
    ['HEVC Main', 'hvc1.1.6.L120.B0'],
    ['HEVC Main 10', 'hvc1.2.4.L120.B0'],
    ['Dolby Vision Profile 5', 'dvhe.05.06'],
    ['AV1 Main 8-bit', 'av01.0.08M.08'],
    ['AV1 Main 10-bit', 'av01.0.08M.10'],
    ['VP9 Profile 0', 'vp09.00.40.08'],
    ['AAC LC', 'mp4a.40.2', true],
    ['AC-3', 'ac-3', true],
    ['E-AC-3', 'ec-3', true]
  ];
  var remaining = profiles.length;
  progress.textContent = 'Checking codecs…';
  profiles.forEach(function (profile) {
    var audio = profile[2];
    var type = (audio ? 'audio' : 'video') + '/mp4; codecs="' + profile[1] + '"';
    var element = document.createElement(audio ? 'audio' : 'video');
    var playable = missing;
    try {
      if (typeof element.canPlayType === 'function') {
        var answer = element.canPlayType(type);
        playable = answer === '' ? 'unsupported' : answer === 'probably' ? 'probably' : answer === 'maybe' ? 'maybe' : missing;
      }
    } catch (error) { playable = 'error'; }
    var prefix = 'canPlayType: ' + playable + ' · MediaCapabilities: ';
    var output = row(codecs, profile[0] + ' (' + profile[1] + ')', prefix + 'checking…');
    var done = false;
    var timer = setTimeout(function () { finish('timed out'); }, 2000);
    function finish(result) {
      if (done) return;
      done = true;
      clearTimeout(timer);
      output.textContent = prefix + result;
      if (--remaining === 0) progress.textContent = 'Checks complete.';
    }
    var config = { type: 'file' };
    if (audio) config.audio = { contentType: type, channels: '2', bitrate: 192000, samplerate: 48000 };
    else config.video = { contentType: type, width: 1920, height: 1080, bitrate: 8000000, framerate: 24 };
    try {
      var api = navigator.mediaCapabilities;
      if (!api || typeof api.decodingInfo !== 'function') return finish(missing);
      api.decodingInfo(config).then(function (info) {
        if (!info || typeof info.supported !== 'boolean') return finish(missing);
        if (!info.supported) return finish('unsupported');
        finish('supported; smooth: ' + yesNo(info.smooth) + '; power efficient: ' + yesNo(info.powerEfficient));
      }, function () { finish('query rejected'); });
    } catch (error) { finish('error'); }
  });
}());
