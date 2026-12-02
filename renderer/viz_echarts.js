/*
 * SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
 *
 * Apache ECharts option generator and SSR SVG renderer for Ozma rich
 * visualizations.
 */

'use strict';

const echarts = require('echarts');

const DEFAULT_PALETTE = Object.freeze([
  '#5b6fff',
  '#42d392',
  '#f0b94a',
  '#f26464',
  '#38bdf8',
  '#a78bfa',
]);

const RICH_KINDS = new Set([
  'sankey',
  'treemap',
  'radial_treemap',
  'sunburst',
  'donut',
  'pie',
  'heatmap',
  'radar',
  'area',
  'scatter',
  'topology',
  'waterfall',
  'candlestick',
]);

function isPlainObject(value) {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function finiteNumber(value, fallback = 0) {
  if (typeof value === 'number' && Number.isFinite(value)) return value;
  if (typeof value === 'string' && value.trim() !== '') {
    const parsed = Number(value);
    if (Number.isFinite(parsed)) return parsed;
  }
  return fallback;
}

function clamp(value, min, max) {
  return Math.min(max, Math.max(min, value));
}

function clampInt(value, min, max, fallback) {
  const n = finiteNumber(value, fallback);
  return Math.round(clamp(n, min, max));
}

function asString(value, fallback = '', maxLen = 128) {
  if (value === null || value === undefined) return fallback;
  return String(value).slice(0, maxLen);
}

function readPath(obj, keyPath) {
  if (!isPlainObject(obj) || typeof keyPath !== 'string' || !keyPath) return undefined;
  if (Object.prototype.hasOwnProperty.call(obj, keyPath)) return obj[keyPath];
  const parts = keyPath.split('.');
  let cur = obj;
  for (const part of parts) {
    if (!isPlainObject(cur) || !Object.prototype.hasOwnProperty.call(cur, part)) return undefined;
    cur = cur[part];
  }
  return cur;
}

function readVizData(widget, options, keys) {
  for (const key of keys) {
    if (widget[key] !== undefined) return widget[key];
  }
  const metric = typeof widget.metric === 'string' ? widget.metric : '';
  const bound = metric && isPlainObject(options.data) ? readPath(options.data, metric) : undefined;
  if (bound !== undefined) {
    if (isPlainObject(bound)) {
      for (const key of keys) {
        if (bound[key] !== undefined) return bound[key];
      }
    }
    return bound;
  }
  return undefined;
}

function buildHierarchyNodes(items, depth = 0, maxDepth = 4) {
  if (!Array.isArray(items) || depth > maxDepth) return [];
  return items.slice(0, 256).map((item, idx) => {
    if (!isPlainObject(item)) {
      return { name: `Item ${idx + 1}`, value: Math.max(0.001, finiteNumber(item, 1)) };
    }
    const name = asString(item.label ?? item.name ?? item.id, `Item ${idx + 1}`, 64);
    const children = Array.isArray(item.children) && depth < maxDepth
      ? buildHierarchyNodes(item.children, depth + 1, maxDepth)
      : [];
    const node = { name };
    if (typeof item.color === 'string' && item.color.trim()) {
      node.itemStyle = { color: item.color.trim() };
    }
    if (children.length > 0) {
      node.children = children;
    } else {
      node.value = Math.max(0.001, finiteNumber(item.value ?? item.size ?? item.weight, 1));
    }
    return node;
  });
}

function buildSankeySeries(widget, options) {
  const bound = typeof widget.metric === 'string' && isPlainObject(options.data)
    ? readPath(options.data, widget.metric)
    : undefined;
  const rawNodes = Array.isArray(widget.nodes)
    ? widget.nodes
    : (isPlainObject(bound) && Array.isArray(bound.nodes) ? bound.nodes : []);
  const rawLinks = Array.isArray(widget.links ?? widget.edges ?? widget.flows)
    ? (widget.links ?? widget.edges ?? widget.flows)
    : (isPlainObject(bound) && Array.isArray(bound.links ?? bound.edges) ? (bound.links ?? bound.edges) : []);

  const idToName = new Map();
  const seenNames = new Set();
  const data = [];

  for (let i = 0; i < Math.min(rawNodes.length, 256); i += 1) {
    const item = rawNodes[i];
    const id = asString(isPlainObject(item) ? (item.id ?? item.name ?? item.label) : item, `n${i}`, 64) || `n${i}`;
    const name = asString(isPlainObject(item) ? (item.label ?? item.name ?? id) : id, id, 64) || id;
    if (seenNames.has(name)) {
      idToName.set(id, name);
      continue;
    }
    seenNames.add(name);
    idToName.set(id, name);
    const entry = { name };
    if (isPlainObject(item) && typeof item.color === 'string' && item.color.trim()) {
      entry.itemStyle = { color: item.color.trim() };
    }
    data.push(entry);
  }

  const links = [];
  for (let i = 0; i < Math.min(rawLinks.length, 1024); i += 1) {
    const link = rawLinks[i];
    if (!isPlainObject(link)) continue;
    const rawSrc = asString(link.source ?? link.from, '', 64);
    const rawDst = asString(link.target ?? link.to, '', 64);
    if (!rawSrc || !rawDst || rawSrc === rawDst) continue;
    if (!idToName.has(rawSrc)) {
      idToName.set(rawSrc, rawSrc);
      if (!seenNames.has(rawSrc)) {
        seenNames.add(rawSrc);
        data.push({ name: rawSrc });
      }
    }
    if (!idToName.has(rawDst)) {
      idToName.set(rawDst, rawDst);
      if (!seenNames.has(rawDst)) {
        seenNames.add(rawDst);
        data.push({ name: rawDst });
      }
    }
    links.push({
      source: idToName.get(rawSrc),
      target: idToName.get(rawDst),
      value: Math.max(0.1, finiteNumber(link.value ?? link.weight, 1)),
    });
  }

  return {
    type: 'sankey',
    emphasis: { focus: 'adjacency' },
    labelLayout: { hideOverlap: true },
    lineStyle: { color: 'gradient', curveness: 0.5 },
    data,
    links,
  };
}

function buildHeatmapOption(widget, options, base) {
  const raw = readVizData(widget, options, ['matrix', 'cells', 'grid', 'rows', 'values', 'data']);
  let matrix = [];
  if (Array.isArray(raw) && raw.length > 0 && Array.isArray(raw[0])) {
    matrix = raw.slice(0, 64).map((r) => (Array.isArray(r) ? r.slice(0, 64) : []));
  } else if (Array.isArray(raw) && raw.length > 0) {
    const cols = clampInt(widget.cols ?? widget.columns, 1, 64, Math.ceil(Math.sqrt(raw.length)));
    for (let r = 0; r < raw.length && matrix.length < 64; r += cols) {
      matrix.push(raw.slice(r, r + cols));
    }
  }

  const rowCount = matrix.length;
  const colCount = matrix.reduce((m, r) => Math.max(m, r.length), 0);
  const points = [];
  let minVal = Infinity;
  let maxVal = -Infinity;
  for (let r = 0; r < rowCount; r += 1) {
    for (let c = 0; c < matrix[r].length; c += 1) {
      const cell = matrix[r][c];
      const v = isPlainObject(cell) ? finiteNumber(cell.value, 0) : finiteNumber(cell, 0);
      minVal = Math.min(minVal, v);
      maxVal = Math.max(maxVal, v);
      points.push([c, r, v]);
    }
  }
  const min = Number.isFinite(widget.min) ? widget.min : (Number.isFinite(minVal) ? minVal : 0);
  const max = Number.isFinite(widget.max) ? widget.max : (Number.isFinite(maxVal) && maxVal > min ? maxVal : min + 1);

  return {
    ...base,
    tooltip: { trigger: 'item' },
    grid: { left: 32, right: 16, top: 24, bottom: 24 },
    xAxis: { type: 'category', data: Array.from({ length: Math.max(1, colCount) }, (_, i) => String(i)) },
    yAxis: { type: 'category', data: Array.from({ length: Math.max(1, rowCount) }, (_, i) => String(i)) },
    visualMap: {
      min,
      max,
      show: false,
      inRange: { color: ['#5b6fff', '#f0b94a', '#f26464'] },
    },
    series: [{
      type: 'heatmap',
      data: points,
      labelLayout: { hideOverlap: true },
    }],
  };
}

function buildRadarOption(widget, options, base) {
  const rawSeries = Array.isArray(widget.series) ? widget.series : null;
  const rawValues = readVizData(widget, options, ['values', 'data']);
  const seriesList = rawSeries
    ? rawSeries.slice(0, 8).map((s, idx) => ({
        name: asString(s?.label ?? s?.name, `Series ${idx + 1}`, 48),
        value: Array.isArray(s?.values) ? s.values.map((v) => finiteNumber(v, 0)) : [],
      }))
    : (Array.isArray(rawValues)
        ? [{ name: asString(widget.label, 'Series 1', 48), value: rawValues.map((v) => finiteNumber(v, 0)) }]
        : []);

  const rawAxes = Array.isArray(widget.axes ?? widget.labels) ? (widget.axes ?? widget.labels) : [];
  const axisCount = Math.max(3, rawAxes.length, seriesList[0]?.value?.length || 0);
  const max = finiteNumber(widget.max, 100);
  const indicator = Array.from({ length: axisCount }, (_, i) => {
    const a = rawAxes[i];
    const name = a !== undefined
      ? asString(isPlainObject(a) ? (a.label ?? a.name) : a, `A${i + 1}`, 24)
      : `A${i + 1}`;
    return { name, max };
  });

  return {
    ...base,
    tooltip: { trigger: 'item' },
    radar: { indicator },
    series: [{
      type: 'radar',
      data: seriesList,
      labelLayout: { hideOverlap: true },
    }],
  };
}

function buildTopologySeries(widget, options) {
  const bound = typeof widget.metric === 'string' && isPlainObject(options.data)
    ? readPath(options.data, widget.metric)
    : undefined;
  const rawNodes = Array.isArray(widget.nodes)
    ? widget.nodes
    : (isPlainObject(bound) && Array.isArray(bound.nodes) ? bound.nodes : []);
  const rawEdges = Array.isArray(widget.edges ?? widget.links)
    ? (widget.edges ?? widget.links)
    : (isPlainObject(bound) && Array.isArray(bound.edges ?? bound.links) ? (bound.edges ?? bound.links) : []);

  let hasCoords = false;
  const nodes = rawNodes.slice(0, 256).map((item, idx) => {
    const id = asString(isPlainObject(item) ? (item.id ?? item.name ?? item.label) : item, `n${idx}`, 64) || `n${idx}`;
    const name = asString(isPlainObject(item) ? (item.label ?? item.name ?? id) : id, id, 64);
    const node = { id, name, symbolSize: 22 };
    if (isPlainObject(item) && Number.isFinite(item.x) && Number.isFinite(item.y)) {
      hasCoords = true;
      node.x = item.x * 100;
      node.y = item.y * 100;
    }
    if (isPlainObject(item) && (item.shape === 'rect' || item.shape === 'box')) {
      node.symbol = 'rect';
    }
    if (isPlainObject(item) && typeof item.color === 'string' && item.color.trim()) {
      node.itemStyle = { color: item.color.trim() };
    }
    return node;
  });

  const links = rawEdges.slice(0, 1024)
    .filter(isPlainObject)
    .map((edge) => ({
      source: asString(edge.source ?? edge.from, '', 64),
      target: asString(edge.target ?? edge.to, '', 64),
    }))
    .filter((edge) => edge.source && edge.target);

  return {
    type: 'graph',
    layout: hasCoords ? 'none' : 'circular',
    roam: false,
    data: nodes,
    links,
    emphasis: { focus: 'adjacency' },
    label: { show: true, position: 'bottom' },
    labelLayout: { hideOverlap: true },
    lineStyle: { curveness: 0.1 },
  };
}

function buildWaterfallOption(widget, options, base) {
  const raw = readVizData(widget, options, ['steps', 'items', 'values', 'data']);
  const items = Array.isArray(raw) ? raw.slice(0, 64) : [];
  const labels = [];
  const baseData = [];
  const barData = [];
  let running = 0;

  for (let i = 0; i < items.length; i += 1) {
    const item = items[i];
    const isTotal = isPlainObject(item) && item.total === true;
    const delta = isPlainObject(item) ? finiteNumber(item.delta ?? item.value, 0) : finiteNumber(item, 0);
    const label = isPlainObject(item) ? asString(item.label ?? item.name, `Step ${i + 1}`, 24) : `Step ${i + 1}`;
    labels.push(label);

    if (isTotal) {
      const totalVal = item.value !== undefined ? finiteNumber(item.value, running) : running;
      running = totalVal;
      baseData.push(0);
      barData.push({ value: totalVal, itemStyle: { color: DEFAULT_PALETTE[0] } });
    } else if (delta >= 0) {
      baseData.push(running);
      running += delta;
      barData.push({ value: delta, itemStyle: { color: DEFAULT_PALETTE[1] } });
    } else {
      running += delta;
      baseData.push(running);
      barData.push({ value: Math.abs(delta), itemStyle: { color: DEFAULT_PALETTE[3] } });
    }
  }

  return {
    ...base,
    tooltip: { trigger: 'axis', axisPointer: { type: 'shadow' } },
    xAxis: { type: 'category', data: labels },
    yAxis: { type: 'value' },
    series: [
      {
        type: 'bar',
        stack: 'waterfall',
        silent: true,
        itemStyle: { borderColor: 'transparent', color: 'transparent' },
        data: baseData,
      },
      {
        type: 'bar',
        stack: 'waterfall',
        data: barData,
        labelLayout: { hideOverlap: true },
      },
    ],
  };
}

/**
 * Convert an Ozma Display IR widget into an Apache ECharts option object.
 *
 * Supports all 13 rich representations with Ozma accessibility & UX defaults.
 */
function widgetToEChartsOption(widget, options = {}) {
  if (!isPlainObject(widget)) {
    throw new TypeError('widget must be a plain object');
  }
  const kind = String(widget.type || widget.kind || '').toLowerCase();
  if (!RICH_KINDS.has(kind)) {
    throw new RangeError(`unsupported rich visualization kind "${kind}"`);
  }

  const base = {
    animation: options.animation === true,
    backgroundColor: typeof widget.background === 'string'
      ? widget.background
      : (typeof options.background === 'string' ? options.background : 'transparent'),
    color: Array.isArray(options.palette) && options.palette.length > 0 ? options.palette : DEFAULT_PALETTE,
    aria: { enabled: true },
  };

  if (typeof widget.label === 'string' && widget.label.trim()) {
    base.title = {
      text: widget.label.trim(),
      left: 8,
      top: 4,
      textStyle: { fontSize: 12, color: '#e5e7eb' },
    };
  }

  switch (kind) {
    case 'sankey':
      return {
        ...base,
        tooltip: { trigger: 'item' },
        series: [buildSankeySeries(widget, options)],
      };

    case 'treemap': {
      const raw = readVizData(widget, options, ['items', 'nodes', 'children_data', 'values', 'data']);
      return {
        ...base,
        tooltip: { trigger: 'item' },
        series: [{
          type: 'treemap',
          roam: false,
          breadcrumb: { show: true },
          label: { show: true },
          labelLayout: { hideOverlap: true },
          data: buildHierarchyNodes(Array.isArray(raw) ? raw : []),
        }],
      };
    }

    case 'radial_treemap':
    case 'sunburst': {
      const raw = readVizData(widget, options, ['items', 'nodes', 'values', 'data']);
      return {
        ...base,
        tooltip: { trigger: 'item' },
        series: [{
          type: 'sunburst',
          radius: kind === 'radial_treemap' ? ['18%', '92%'] : ['24%', '92%'],
          label: { rotate: 'radial' },
          labelLayout: { hideOverlap: true },
          data: buildHierarchyNodes(Array.isArray(raw) ? raw : []),
        }],
      };
    }

    case 'donut':
    case 'pie': {
      const raw = readVizData(widget, options, ['segments', 'slices', 'items', 'values', 'data']);
      const data = Array.isArray(raw)
        ? raw.slice(0, 64).map((item, idx) => ({
            name: isPlainObject(item) ? asString(item.label ?? item.name, `Slice ${idx + 1}`, 48) : `Slice ${idx + 1}`,
            value: Math.max(0, isPlainObject(item) ? finiteNumber(item.value ?? item.count, 0) : finiteNumber(item, 0)),
          }))
        : [];
      return {
        ...base,
        tooltip: { trigger: 'item' },
        series: [{
          type: 'pie',
          radius: kind === 'donut' ? ['52%', '82%'] : ['0%', '82%'],
          labelLayout: { hideOverlap: true },
          data,
        }],
      };
    }

    case 'heatmap':
      return buildHeatmapOption(widget, options, base);

    case 'radar':
      return buildRadarOption(widget, options, base);

    case 'area': {
      const raw = readVizData(widget, options, ['values', 'points', 'data']);
      const values = Array.isArray(raw) ? raw.slice(0, 1024).map((v) => finiteNumber(v, 0)) : [];
      return {
        ...base,
        tooltip: { trigger: 'axis' },
        xAxis: { type: 'category', boundaryGap: false, data: values.map((_, i) => String(i)) },
        yAxis: { type: 'value' },
        series: [{
          type: 'line',
          smooth: true,
          areaStyle: { opacity: 0.35 },
          labelLayout: { hideOverlap: true },
          data: values,
        }],
      };
    }

    case 'scatter': {
      const raw = readVizData(widget, options, ['points', 'values', 'data']);
      const points = [];
      for (const item of Array.isArray(raw) ? raw.slice(0, 1024) : []) {
        if (Array.isArray(item) && item.length >= 2) {
          points.push([finiteNumber(item[0], 0), finiteNumber(item[1], 0)]);
        } else if (isPlainObject(item)) {
          points.push([finiteNumber(item.x, 0), finiteNumber(item.y, 0)]);
        }
      }
      return {
        ...base,
        tooltip: { trigger: 'item' },
        xAxis: { type: 'value' },
        yAxis: { type: 'value' },
        series: [{
          type: 'scatter',
          symbolSize: 8,
          labelLayout: { hideOverlap: true },
          data: points,
        }],
      };
    }

    case 'topology':
      return {
        ...base,
        tooltip: { trigger: 'item' },
        series: [buildTopologySeries(widget, options)],
      };

    case 'waterfall':
      return buildWaterfallOption(widget, options, base);

    case 'candlestick': {
      const raw = readVizData(widget, options, ['candles', 'bars', 'values', 'data']);
      const candles = [];
      for (const item of Array.isArray(raw) ? raw.slice(0, 256) : []) {
        if (Array.isArray(item) && item.length >= 4) {
          const [o, h, l, c] = item.map((v) => finiteNumber(v, 0));
          candles.push([o, c, l, h]);
        } else if (isPlainObject(item)) {
          const o = finiteNumber(item.open ?? item.o, 0);
          const h = finiteNumber(item.high ?? item.h, 0);
          const l = finiteNumber(item.low ?? item.l, 0);
          const c = finiteNumber(item.close ?? item.c, 0);
          candles.push([o, c, l, h]);
        }
      }
      return {
        ...base,
        tooltip: { trigger: 'axis' },
        xAxis: { type: 'category', data: candles.map((_, i) => String(i)) },
        yAxis: { type: 'value', scale: true },
        series: [{
          type: 'candlestick',
          labelLayout: { hideOverlap: true },
          data: candles,
        }],
      };
    }

    default:
      throw new RangeError(`unsupported rich visualization kind "${kind}"`);
  }
}

/**
 * Render an Ozma rich widget to a standalone SVG string using ECharts SSR.
 */
function renderEChartsSvg(widget, options = {}) {
  const width = clampInt(options.width ?? widget?.w, 64, 4096, 640);
  const height = clampInt(options.height ?? widget?.h, 64, 4096, 400);
  const option = widgetToEChartsOption(widget, options);
  const chart = echarts.init(null, null, {
    renderer: 'svg',
    ssr: true,
    width,
    height,
  });
  try {
    chart.setOption(option);
    return chart.renderToSVGString();
  } finally {
    chart.dispose();
  }
}

module.exports = {
  RICH_KINDS,
  widgetToEChartsOption,
  renderEChartsSvg,
};
