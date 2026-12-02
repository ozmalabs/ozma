// SPDX-License-Identifier: AGPL-3.0-only WITH OzmaPluginException
/**
 * Pure Node tests for the semantic display IR render adapter.
 *
 * Run with: node --test renderer/*.test.mjs
 */

import test from 'node:test';
import assert from 'node:assert/strict';

import displayIr from './display_ir.js';
import vizEcharts from './viz_echarts.js';

const {
  DisplayIrError,
  MAX_DIMENSION,
  MAX_WIDGETS,
  applyData,
  irToRenderPlan,
  planToLvgl,
  planToSvg,
} = displayIr;

const {
  RICH_KINDS,
  widgetToEChartsOption,
  renderEChartsSvg,
} = vizEcharts;

function layout(widgets, overrides = {}) {
  return {
    id: 'test-layout',
    name: 'Test',
    width: 320,
    height: 240,
    background: '#0a0a0f',
    widgets,
    ...overrides,
  };
}

function flatten(ops) {
  const output = [];
  for (const op of ops) {
    if (op.op === 'group') output.push(...flatten(op.children));
    else output.push(op);
  }
  return output;
}

function allOps(plan) {
  return flatten(plan.ops);
}

function gauge(overrides = {}) {
  return {
    type: 'gauge',
    x: 10,
    y: 10,
    w: 180,
    h: 180,
    metric: 'cpu',
    min: 0,
    max: 100,
    label: 'CPU',
    unit: '%',
    decimals: 0,
    warn: 70,
    crit: 90,
    ...overrides,
  };
}

/* ------------------------------------------------------------------------- */
/* Gauge geometry and thresholds                                              */
/* ------------------------------------------------------------------------- */

test('gauge emits track, value arc, ticks, value text and label', () => {
  const plan = irToRenderPlan(layout([gauge()]), { data: { cpu: 50 } });
  const ops = allOps(plan);

  const arcs = ops.filter((op) => op.op === 'arc');
  assert.equal(arcs.length, 2);
  const valueArc = arcs.find((op) => op.role === 'gauge-value');
  assert.ok(valueArc);
  assert.equal(valueArc.startAngle, 135);
  assert.equal(valueArc.endAngle, 270);
  assert.equal(valueArc.stroke, '#5b6fff');

  assert.equal(ops.filter((op) => op.op === 'line').length, 5);
  const valueText = ops.find((op) => op.id.endsWith('.value-text'));
  assert.equal(valueText.text, '50%');
  assert.equal(ops.find((op) => op.id.endsWith('.label')).text, 'CPU');
});

test('gauge threshold colour follows warn/crit and value is clamped', () => {
  const plan = irToRenderPlan(layout([gauge()]), { data: { cpu: 75 } });
  let valueArc = allOps(plan).find((op) => op.role === 'gauge-value');
  assert.equal(valueArc.stroke, '#f0b94a');

  const high = irToRenderPlan(layout([gauge()]), { data: { cpu: 150 } });
  valueArc = allOps(high).find((op) => op.role === 'gauge-value');
  assert.equal(valueArc.endAngle, 405);
  assert.equal(allOps(high).find((op) => op.role === 'value-text').text, '100%');

  const low = irToRenderPlan(layout([gauge()]), { data: { cpu: -50 } });
  valueArc = allOps(low).find((op) => op.role === 'gauge-value');
  assert.equal(valueArc.endAngle, 135);
});

test('domain thresholds and severity bands are preserved in the plan', () => {
  const widget = gauge({
    warn: undefined,
    crit: undefined,
    domain: {
      min: 0,
      max: 100,
      thresholds: [
        { at: 80, severity: 'warning', color: '#ffaa00' },
        { at: 95, severity: 'critical', color: '#ff0000' },
      ],
    },
  });
  const plan = irToRenderPlan(layout([widget]), { data: { cpu: 96 } });
  const valueArc = allOps(plan).find((op) => op.role === 'gauge-value');
  assert.equal(valueArc.stroke, '#ff0000');
  assert.deepEqual(valueArc.thresholds.map((item) => item.at), [80, 95]);
});

/* ------------------------------------------------------------------------- */
/* Bar, number, text                                                          */
/* ------------------------------------------------------------------------- */

test('bar geometry carries value, range, orientation and threshold colour', () => {
  const bar = {
    type: 'bar',
    x: 20,
    y: 20,
    w: 200,
    h: 40,
    metric: 'mem',
    min: 0,
    max: 100,
    label: 'Memory',
    unit: '%',
    warn: 80,
    crit: 95,
    decimals: 0,
  };
  const plan = irToRenderPlan(layout([bar]), { data: { mem: 50 } });
  const op = allOps(plan).find((item) => item.op === 'bar');
  assert.equal(op.value, 50);
  assert.equal(op.w, 200);
  assert.equal(op.orientation, 'horizontal');
  assert.equal(op.fill, '#5b6fff');

  const svg = planToSvg(plan);
  assert.match(svg, /width="100"/);
  assert.ok(svg.includes('Memory'));
  assert.ok(svg.includes('50%'));

  const warning = irToRenderPlan(layout([bar]), { data: { mem: 90 } });
  assert.equal(allOps(warning).find((item) => item.op === 'bar').fill, '#f0b94a');
});

test('number and text widgets emit formatted value and template text', () => {
  const number = {
    type: 'number',
    x: 0,
    y: 0,
    w: 160,
    h: 80,
    metric: 'temp',
    min: 0,
    max: 120,
    decimals: 1,
    unit: 'celsius',
    label: 'Temp',
  };
  const text = {
    type: 'text',
    x: 0,
    y: 100,
    w: 300,
    h: 40,
    text: 'Node {node_name}: {temp}',
    font_size: 18,
  };
  const plan = irToRenderPlan(layout([number, text]), {
    data: { temp: 42.25, node_name: 'alpha' },
  });
  const ops = allOps(plan);
  assert.equal(ops.find((op) => op.id.endsWith('.value-text')).text, '42.3°C');
  assert.equal(ops.find((op) => op.id.endsWith('.text')).text, 'Node alpha: 42.3');

  const plan2 = applyData(plan, { temp: 50, node_name: 'beta' });
  assert.equal(allOps(plan2).find((op) => op.id.endsWith('.text')).text, 'Node beta: 50.0');
});

/* ------------------------------------------------------------------------- */
/* Sparkline and status                                                       */
/* ------------------------------------------------------------------------- */

test('sparkline maps values into bounded geometry', () => {
  const spark = {
    type: 'sparkline',
    x: 10,
    y: 10,
    w: 200,
    h: 100,
    metric: 'history',
    min: 0,
    max: 100,
    label: 'Load',
    decimals: 0,
  };
  const plan = irToRenderPlan(layout([spark]), {
    data: { history: [0, 50, 100] },
  });
  const line = allOps(plan).find((op) => op.role === 'sparkline');
  assert.equal(line.points.length, 3);
  assert.deepEqual(line.points[0], [10, 110]);
  assert.deepEqual(line.points[1], [110, 60]);
  assert.deepEqual(line.points[2], [210, 10]);

  applyData(plan, { history: [100, 100] });
  assert.equal(line.points.length, 2);
  assert.deepEqual(line.points[0], [10, 10]);
  assert.equal(allOps(plan).find((op) => op.id.endsWith('.value-text')).text, '100');
});

test('status supports online, offline and icon primitives', () => {
  const status = {
    type: 'status',
    x: 0,
    y: 0,
    w: 160,
    h: 40,
    metric: 'online',
    label: 'Node',
  };
  const online = irToRenderPlan(layout([status]), { data: { online: true } });
  const dot = allOps(online).find((op) => op.role === 'status-dot');
  assert.equal(dot.fill, '#42d392');
  assert.equal(allOps(online).find((op) => op.role === 'status-text').text, 'Online');

  const offline = irToRenderPlan(layout([status]), { data: { online: false } });
  assert.equal(allOps(offline).find((op) => op.role === 'status-dot').fill, '#f26464');
  assert.equal(allOps(offline).find((op) => op.role === 'status-text').text, 'Offline');

  const icon = irToRenderPlan(layout([{
    type: 'icon',
    x: 0,
    y: 0,
    w: 64,
    h: 64,
    icon: 'cpu',
    label: 'CPU',
  }]));
  assert.ok(allOps(icon).some((op) => op.op === 'icon' && op.name === 'cpu'));
});

/* ------------------------------------------------------------------------- */
/* Fallbacks, theme, clipping and determinism                                 */
/* ------------------------------------------------------------------------- */

test('image widgets emit safe image references and placeholders', () => {
  const safe = irToRenderPlan(layout([{
    type: 'image',
    x: 0,
    y: 0,
    w: 64,
    h: 64,
    url: 'data:image/png;base64,AAAA',
    label: 'Logo',
  }]));
  const svg = planToSvg(safe);
  assert.ok(svg.includes('<image '));
  assert.ok(svg.includes('data:image/png;base64,AAAA'));

  const unsafe = irToRenderPlan(layout([{
    type: 'image',
    x: 0,
    y: 0,
    w: 64,
    h: 64,
    url: 'javascript:alert(1)',
  }]));
  const unsafeSvg = planToSvg(unsafe);
  assert.equal(unsafeSvg.includes('javascript:'), false);
  assert.ok(allOps(unsafe).some((op) => op.op === 'rect'));
});

test('table, card and unknown widget kinds fall back safely', () => {
  const plan = irToRenderPlan(layout([
    { type: 'table', x: 0, y: 0, w: 200, h: 100, label: 'Facts', rows: [['a', '1'], ['b', '2']] },
    { type: 'card', x: 210, y: 0, w: 100, h: 100, label: 'Card', metric: 'x', min: 0, max: 10 },
    { type: 'mystery', x: 0, y: 110, w: 100, h: 50, label: 'Unknown' },
  ]), { data: { x: 3 } });
  const ops = allOps(plan);
  assert.ok(ops.some((op) => op.id.endsWith('.header')));
  assert.ok(ops.some((op) => op.id.endsWith('.r0.c1') && op.text === '1'));
  assert.ok(plan.warnings.some((warning) => warning.includes('card fallback')));
});

test('theme tokens resolve references and override defaults', () => {
  const plan = irToRenderPlan(layout([gauge({ color: undefined })]), {
    data: { cpu: 10 },
    theme: {
      tokens: {
        color: {
          accent: { $type: 'color', $value: '#123456' },
          track: { $type: 'color', $value: '#222222' },
        },
        gauge: {
          fill: { $type: 'color', $value: '{color.accent}' },
        },
      },
    },
  });
  const arcs = allOps(plan).filter((op) => op.op === 'arc');
  assert.equal(arcs[0].stroke, '#222222');
  assert.equal(arcs[1].stroke, '#123456');
});

test('widgets are clipped to the canvas and fully outside widgets are skipped', () => {
  const plan = irToRenderPlan(layout([
    { type: 'rect', x: -10, y: 10, w: 40, h: 40 },
    { type: 'bar', x: 400, y: 10, w: 40, h: 40 },
  ], { width: 100, height: 100 }));
  assert.equal(plan.ops.length, 1);
  assert.deepEqual(plan.ops[0].clip, { x: 0, y: 10, w: 30, h: 40 });
  assert.ok(plan.warnings.some((warning) => warning.includes('outside')));
});

test('the same layout produces byte-identical plans', () => {
  const input = layout([gauge(), {
    type: 'sparkline',
    x: 10,
    y: 200,
    w: 200,
    h: 30,
    values: [1, 2, 3],
  }]);
  const first = irToRenderPlan(input, { data: { cpu: 42 } });
  const second = irToRenderPlan(input, { data: { cpu: 42 } });
  assert.equal(JSON.stringify(first), JSON.stringify(second));
});

/* ------------------------------------------------------------------------- */
/* applyData reuses geometry                                                  */
/* ------------------------------------------------------------------------- */

test('applyData mutates bound values without rebuilding operations', () => {
  const plan = irToRenderPlan(layout([gauge(), {
    type: 'bar',
    x: 0,
    y: 200,
    w: 200,
    h: 30,
    metric: 'cpu',
    min: 0,
    max: 100,
    warn: 70,
  }]), { data: { cpu: 10 } });
  const group = plan.ops[0];
  const children = group.children.slice();
  const valueArc = children.find((op) => op.role === 'gauge-value');
  const valueText = children.find((op) => op.role === 'value-text');
  const startAngle = valueArc.startAngle;

  applyData(plan, { cpu: 95 });

  assert.equal(plan.ops[0], group);
  assert.equal(group.children[0], children[0]);
  assert.equal(children.find((op) => op.role === 'gauge-value'), valueArc);
  assert.equal(valueArc.startAngle, startAngle);
  assert.equal(valueArc.endAngle, 391.5);
  assert.equal(valueArc.stroke, '#f26464');
  assert.equal(valueText.text, '95%');
});

/* ------------------------------------------------------------------------- */
/* SVG escaping, determinism and rejection                                    */
/* ------------------------------------------------------------------------- */

test('SVG output escapes text and attributes', () => {
  const plan = irToRenderPlan(layout([{
    type: 'text',
    x: 0,
    y: 0,
    w: 300,
    h: 40,
    text: '<script>alert("x")</script>&"\'' ,
  }]));
  const svg = planToSvg(plan);
  assert.ok(svg.startsWith('<svg '));
  assert.ok(svg.includes('&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;&amp;'));
  assert.equal(svg.includes('<script>'), false);
  assert.ok(svg.includes('viewBox="0 0 320 240"'));
});

test('unknown draw operations are rejected by SVG and LVGL adapters', () => {
  const plan = { width: 100, height: 100, ops: [{ op: 'eval', x: 0, y: 0 }] };
  assert.throws(() => planToSvg(plan), (error) => error instanceof DisplayIrError && error.code === 'UNKNOWN_OP');
  assert.throws(() => planToLvgl(plan), (error) => error instanceof DisplayIrError && error.code === 'UNKNOWN_OP');
});

test('large inputs and huge dimensions are rejected or bounded', () => {
  const widgets = Array.from({ length: MAX_WIDGETS + 1 }, () => ({ type: 'text', w: 1, h: 1 }));
  assert.throws(
    () => irToRenderPlan({ widgets }),
    (error) => error instanceof DisplayIrError && error.code === 'TOO_MANY_WIDGETS',
  );
  assert.throws(
    () => irToRenderPlan({ width: MAX_DIMENSION + 1, widgets: [gauge()] }),
    (error) => error instanceof DisplayIrError && error.code === 'INVALID_SIZE',
  );
});

/* ------------------------------------------------------------------------- */
/* LVGL primitives                                                            */
/* ------------------------------------------------------------------------- */

test('planToLvgl emits deterministic primitives for the core widgets', () => {
  const plan = irToRenderPlan(layout([gauge(), {
    type: 'bar',
    x: 0,
    y: 200,
    w: 200,
    h: 30,
    metric: 'cpu',
  }, {
    type: 'sparkline',
    x: 0,
    y: 0,
    w: 100,
    h: 40,
    values: [1, 2, 3],
  }]), { data: { cpu: 50 } });
  const lvgl = planToLvgl(plan);
  assert.equal(lvgl.target, 'lvgl');
  const types = new Set(lvgl.primitives.map((item) => item.type));
  assert.ok(types.has('lv_arc'));
  assert.ok(types.has('lv_bar'));
  assert.ok(types.has('lv_chart'));
  assert.ok(types.has('lv_label'));
  assert.ok(types.has('lv_obj'));
  assert.equal(JSON.stringify(lvgl), JSON.stringify(planToLvgl(plan)));
});

/* ------------------------------------------------------------------------- */
/* Rich visualization widget kinds                                            */
/* ------------------------------------------------------------------------- */

function assertOpsWithinBounds(ops, bounds) {
  const eps = 0.5;
  for (const op of ops) {
    if (op.op === 'rect') {
      assert.ok(op.x >= bounds.x - eps && op.y >= bounds.y - eps, `rect ${op.id} top-left out of bounds`);
      assert.ok(
        op.x + op.w <= bounds.x + bounds.w + eps && op.y + op.h <= bounds.y + bounds.h + eps,
        `rect ${op.id} bottom-right out of bounds`,
      );
    } else if (op.op === 'line') {
      assert.ok(
        op.x1 >= bounds.x - eps && op.x1 <= bounds.x + bounds.w + eps
        && op.y1 >= bounds.y - eps && op.y1 <= bounds.y + bounds.h + eps,
        `line ${op.id} p1 out of bounds`,
      );
      assert.ok(
        op.x2 >= bounds.x - eps && op.x2 <= bounds.x + bounds.w + eps
        && op.y2 >= bounds.y - eps && op.y2 <= bounds.y + bounds.h + eps,
        `line ${op.id} p2 out of bounds`,
      );
    } else if (op.op === 'arc') {
      assert.ok(
        op.cx >= bounds.x - eps && op.cx <= bounds.x + bounds.w + eps
        && op.cy >= bounds.y - eps && op.cy <= bounds.y + bounds.h + eps,
        `arc ${op.id} center out of bounds`,
      );
    } else if (op.op === 'polyline') {
      for (const [px, py] of op.points) {
        assert.ok(
          px >= bounds.x - eps && px <= bounds.x + bounds.w + eps
          && py >= bounds.y - eps && py <= bounds.y + bounds.h + eps,
          `polyline ${op.id} point out of bounds`,
        );
      }
    }
  }
}

test('sankey emits source/target node rects, flow lines, and labels within bounds', () => {
  const bounds = { x: 10, y: 10, w: 300, h: 200 };
  const plan = irToRenderPlan(layout([{
    type: 'sankey',
    ...bounds,
    label: 'Energy Flow',
    nodes: [
      { id: 'solar', label: 'Solar', column: 0 },
      { id: 'grid', label: 'Grid', column: 0 },
      { id: 'home', label: 'Home', column: 1 },
      { id: 'ev', label: 'EV', column: 1 },
    ],
    links: [
      { source: 'solar', target: 'home', value: 60 },
      { source: 'solar', target: 'ev', value: 30 },
      { source: 'grid', target: 'home', value: 20 },
    ],
  }]));
  assert.equal(plan.warnings.length, 0);
  const ops = allOps(plan);
  assert.equal(ops.filter((op) => op.role === 'sankey-node').length, 4);
  assert.equal(ops.filter((op) => op.role === 'sankey-flow').length, 3);
  assert.ok(ops.some((op) => op.op === 'text' && op.text === 'Energy Flow'));
  assertOpsWithinBounds(ops, bounds);
  assert.ok(planToSvg(plan).includes('<svg'));
  assert.ok(planToLvgl(plan).length > 0);
});

test('treemap emits proportional nested rects and labels within bounds', () => {
  const bounds = { x: 0, y: 0, w: 280, h: 200 };
  const plan = irToRenderPlan(layout([{
    type: 'treemap',
    ...bounds,
    label: 'Disk Usage',
    items: [
      { label: 'Logs', value: 50 },
      {
        label: 'Media',
        value: 30,
        children: [
          { label: 'Video', value: 20 },
          { label: 'Audio', value: 10 },
        ],
      },
      { label: 'Cache', value: 20 },
    ],
  }]));
  assert.equal(plan.warnings.length, 0);
  const ops = allOps(plan);
  assert.ok(ops.filter((op) => op.role === 'treemap-cell').length >= 4);
  assert.ok(ops.some((op) => op.role === 'treemap-group'));
  assert.ok(ops.some((op) => op.op === 'text' && op.text === 'Logs'));
  assertOpsWithinBounds(ops, bounds);
  assert.ok(planToSvg(plan).includes('<rect'));
  assert.ok(planToLvgl(plan).length > 0);
});

test('radial_treemap and sunburst emit concentric multi-ring arc segments', () => {
  const items = [
    {
      label: 'Core',
      value: 60,
      children: [
        { label: 'User', value: 40 },
        { label: 'Sys', value: 20 },
      ],
    },
    {
      label: 'IO',
      value: 40,
      children: [
        { label: 'Net', value: 25 },
        { label: 'Disk', value: 15 },
      ],
    },
  ];
  for (const kind of ['radial_treemap', 'sunburst']) {
    const bounds = { x: 10, y: 10, w: 200, h: 200 };
    const plan = irToRenderPlan(layout([{ type: kind, ...bounds, label: kind, items }]));
    assert.equal(plan.warnings.length, 0);
    const ops = allOps(plan);
    const segs = ops.filter((op) => op.role === `${kind}-segment`);
    assert.equal(segs.length, 6);
    const radii = new Set(segs.map((op) => op.r));
    assert.equal(radii.size, 2);
    assertOpsWithinBounds(ops, bounds);
    assert.ok(planToSvg(plan).includes('<path'));
    assert.ok(planToLvgl(plan).some((p) => p.type === 'lv_arc'));
  }
});

test('donut and pie emit segmented arc slices within bounds', () => {
  const segments = [
    { label: 'Used', value: 65, color: '#5b6fff' },
    { label: 'Free', value: 35, color: '#42d392' },
  ];
  const bounds = { x: 10, y: 10, w: 180, h: 180 };

  const donutPlan = irToRenderPlan(layout([{
    type: 'donut',
    ...bounds,
    metric: 'mem',
    unit: '%',
    decimals: 0,
    segments,
  }]), { data: { mem: 65 } });
  assert.equal(donutPlan.warnings.length, 0);
  const donutOps = allOps(donutPlan);
  assert.equal(donutOps.filter((op) => op.role === 'donut-slice').length, 2);
  assert.ok(donutOps.some((op) => op.role === 'value-text' && op.text === '65%'));
  assertOpsWithinBounds(donutOps, bounds);

  const piePlan = irToRenderPlan(layout([{
    type: 'pie',
    ...bounds,
    segments,
  }]));
  assert.equal(piePlan.warnings.length, 0);
  const pieOps = allOps(piePlan);
  assert.equal(pieOps.filter((op) => op.role === 'pie-slice').length, 2);
  assertOpsWithinBounds(pieOps, bounds);
});

test('heatmap emits 2D grid of color-intensity rect cells within bounds', () => {
  const bounds = { x: 10, y: 10, w: 200, h: 150 };
  const plan = irToRenderPlan(layout([{
    type: 'heatmap',
    ...bounds,
    label: 'Load Matrix',
    matrix: [
      [10, 40, 80],
      [20, 60, 95],
    ],
  }]));
  assert.equal(plan.warnings.length, 0);
  const ops = allOps(plan);
  const cells = ops.filter((op) => op.role === 'heatmap-cell');
  assert.equal(cells.length, 6);
  assert.ok(cells.every((c) => typeof c.opacity === 'number' && c.opacity > 0 && c.opacity <= 1));
  assertOpsWithinBounds(ops, bounds);
  assert.ok(planToSvg(plan).includes('<rect'));
});

test('radar emits multi-axis spokes and polygon lines within bounds', () => {
  const bounds = { x: 10, y: 10, w: 200, h: 200 };
  const plan = irToRenderPlan(layout([{
    type: 'radar',
    ...bounds,
    axes: ['CPU', 'RAM', 'Disk', 'Net', 'GPU'],
    series: [
      { label: 'Node A', values: [80, 65, 40, 90, 55] },
    ],
  }]));
  assert.equal(plan.warnings.length, 0);
  const ops = allOps(plan);
  assert.equal(ops.filter((op) => op.role === 'radar-spoke').length, 5);
  assert.equal(ops.filter((op) => op.role === 'radar-polygon').length, 1);
  assert.equal(ops.filter((op) => op.role === 'radar-edge').length, 5);
  assertOpsWithinBounds(ops, bounds);
  assert.ok(planToSvg(plan).includes('<polygon'));
});

test('area emits baseline and filled time-series lines within bounds', () => {
  const bounds = { x: 10, y: 10, w: 240, h: 120 };
  const plan = irToRenderPlan(layout([{
    type: 'area',
    ...bounds,
    label: 'Throughput',
    values: [12, 28, 22, 45, 38, 60],
  }]));
  assert.equal(plan.warnings.length, 0);
  const ops = allOps(plan);
  assert.ok(ops.some((op) => op.role === 'area-baseline' && op.op === 'line'));
  assert.ok(ops.some((op) => op.role === 'area-fill' && op.op === 'polyline' && op.close === true));
  assert.equal(ops.filter((op) => op.role === 'area-line').length, 5);
  assertOpsWithinBounds(ops, bounds);
  assert.ok(planToSvg(plan).includes('<polygon'));
});

test('scatter emits bounded XY point markers', () => {
  const bounds = { x: 10, y: 10, w: 220, h: 160 };
  const plan = irToRenderPlan(layout([{
    type: 'scatter',
    ...bounds,
    points: [
      [10, 20],
      [30, 50],
      { x: 80, y: 90, r: 5, color: '#f0b94a' },
    ],
  }]));
  assert.equal(plan.warnings.length, 0);
  const ops = allOps(plan);
  assert.equal(ops.filter((op) => op.role === 'scatter-point').length, 3);
  assertOpsWithinBounds(ops, bounds);
  assert.ok(planToSvg(plan).includes('<line'));
});

test('topology emits graph nodes and edges within bounds', () => {
  const bounds = { x: 10, y: 10, w: 260, h: 180 };
  const plan = irToRenderPlan(layout([{
    type: 'topology',
    ...bounds,
    nodes: [
      { id: 'gw', label: 'Gateway', x: 0.2, y: 0.5, shape: 'rect' },
      { id: 'sw', label: 'Switch', x: 0.5, y: 0.5 },
      { id: 'nas', label: 'NAS', x: 0.8, y: 0.5 },
    ],
    edges: [
      { source: 'gw', target: 'sw' },
      { source: 'sw', target: 'nas' },
    ],
  }]));
  assert.equal(plan.warnings.length, 0);
  const ops = allOps(plan);
  assert.equal(ops.filter((op) => op.role === 'topology-node').length, 3);
  assert.equal(ops.filter((op) => op.role === 'topology-edge').length, 2);
  assert.ok(ops.some((op) => op.role === 'topology-node' && op.op === 'rect'));
  assert.ok(ops.some((op) => op.role === 'topology-node' && op.op === 'arc'));
  assertOpsWithinBounds(ops, bounds);
});

test('waterfall and candlestick emit delta/range bars and wicks within bounds', () => {
  const bounds = { x: 10, y: 10, w: 260, h: 160 };

  const wfPlan = irToRenderPlan(layout([{
    type: 'waterfall',
    ...bounds,
    steps: [
      { label: 'Start', delta: 100 },
      { label: 'Add', delta: 40 },
      { label: 'Loss', delta: -25 },
      { label: 'Total', total: true },
    ],
  }]));
  assert.equal(wfPlan.warnings.length, 0);
  const wfOps = allOps(wfPlan);
  assert.equal(wfOps.filter((op) => op.role === 'waterfall-bar').length, 4);
  assertOpsWithinBounds(wfOps, bounds);

  const csPlan = irToRenderPlan(layout([{
    type: 'candlestick',
    ...bounds,
    candles: [
      { open: 100, high: 112, low: 95, close: 108 },
      { open: 108, high: 115, low: 102, close: 103 },
      [103, 120, 100, 118],
    ],
  }]));
  assert.equal(csPlan.warnings.length, 0);
  const csOps = allOps(csPlan);
  assert.equal(csOps.filter((op) => op.role === 'candlestick-wick').length, 3);
  assert.equal(csOps.filter((op) => op.role === 'candlestick-body').length, 3);
  assertOpsWithinBounds(csOps, bounds);
});

test('d3-hierarchy squarified treemap suppresses labels on small cells (<36px or <16px)', () => {
  const bounds = { x: 0, y: 0, w: 240, h: 160 };
  const plan = irToRenderPlan(layout([{
    type: 'treemap',
    ...bounds,
    items: [
      { label: 'Big', value: 90 },
      { label: 'TinyA', value: 2 },
      { label: 'TinyB', value: 1 },
    ],
  }]));
  const ops = allOps(plan);
  const cells = ops.filter((op) => op.role === 'treemap-cell');
  assert.equal(cells.length, 3);
  // Big cell should have a label, tiny cells (<36x16) should have their labels suppressed
  assert.ok(ops.some((op) => op.op === 'text' && op.text === 'Big'));
  assert.ok(!ops.some((op) => op.op === 'text' && op.text === 'TinyA'));
  assert.ok(!ops.some((op) => op.op === 'text' && op.text === 'TinyB'));
  assertOpsWithinBounds(ops, bounds);
});

test('d3Partition radial treemap and sunburst suppress labels on narrow sweeps', () => {
  const bounds = { x: 0, y: 0, w: 220, h: 220 };
  const items = [
    { label: 'Dominant', value: 95 },
    { label: 'Sliver', value: 5 },
  ];
  for (const kind of ['radial_treemap', 'sunburst']) {
    const plan = irToRenderPlan(layout([{ type: kind, ...bounds, items }]));
    const ops = allOps(plan);
    const segs = ops.filter((op) => op.role === `${kind}-segment`);
    assert.equal(segs.length, 2);
    assert.ok(ops.some((op) => op.op === 'text' && op.text === 'Dominant'));
    assert.ok(!ops.some((op) => op.op === 'text' && op.text === 'Sliver'));
    assertOpsWithinBounds(ops, bounds);
  }
});

test('d3-sankey emits smooth flow polylines and handles cyclic links safely', () => {
  const bounds = { x: 0, y: 0, w: 300, h: 180 };
  const plan = irToRenderPlan(layout([{
    type: 'sankey',
    ...bounds,
    nodes: [{ id: 'a', label: 'A' }, { id: 'b', label: 'B' }, { id: 'c', label: 'C' }],
    links: [
      { source: 'a', target: 'b', value: 40 },
      { source: 'b', target: 'c', value: 30 },
      { source: 'c', target: 'a', value: 10 }, // cycle must be broken safely
    ],
  }]));
  assert.equal(plan.warnings.length, 0);
  const ops = allOps(plan);
  const flows = ops.filter((op) => op.role === 'sankey-flow');
  assert.equal(flows.length, 2);
  assert.ok(flows.every((f) => f.op === 'polyline' && f.points.length >= 2));
  assertOpsWithinBounds(ops, bounds);
});

test('widgetToEChartsOption supports all 13 rich representations with Ozma UX/a11y defaults', () => {
  const widgets = {
    sankey: {
      type: 'sankey',
      nodes: [{ id: 'a', label: 'A' }, { id: 'b', label: 'B' }],
      links: [{ source: 'a', target: 'b', value: 25 }],
    },
    treemap: {
      type: 'treemap',
      items: [{ label: 'Root', value: 10, children: [{ label: 'Leaf', value: 10 }] }],
    },
    radial_treemap: {
      type: 'radial_treemap',
      items: [{ label: 'Core', value: 60, children: [{ label: 'User', value: 60 }] }],
    },
    sunburst: {
      type: 'sunburst',
      items: [{ label: 'IO', value: 40, children: [{ label: 'Net', value: 40 }] }],
    },
    donut: { type: 'donut', segments: [{ label: 'Used', value: 65 }, { label: 'Free', value: 35 }] },
    pie: { type: 'pie', segments: [{ label: 'A', value: 50 }, { label: 'B', value: 50 }] },
    heatmap: { type: 'heatmap', matrix: [[10, 40], [60, 90]] },
    radar: { type: 'radar', axes: ['CPU', 'RAM', 'Net'], series: [{ label: 'N1', values: [80, 60, 70] }] },
    area: { type: 'area', values: [10, 20, 15, 30] },
    scatter: { type: 'scatter', points: [[1, 2], [3, 4]] },
    topology: {
      type: 'topology',
      nodes: [{ id: 'gw', label: 'GW' }, { id: 'sw', label: 'SW' }],
      edges: [{ source: 'gw', target: 'sw' }],
    },
    waterfall: { type: 'waterfall', steps: [{ label: 'Start', delta: 50 }, { label: 'Total', total: true }] },
    candlestick: { type: 'candlestick', candles: [[100, 110, 95, 105]] },
  };

  assert.equal(Object.keys(widgets).length, RICH_KINDS.size);
  for (const [kind, w] of Object.entries(widgets)) {
    const opt = widgetToEChartsOption(w);
    assert.equal(opt.aria?.enabled, true, `${kind} should enable aria`);
    assert.ok(opt.tooltip?.trigger, `${kind} should set tooltip.trigger`);
    const lastSeries = opt.series[opt.series.length - 1];
    assert.equal(lastSeries.labelLayout?.hideOverlap, true, `${kind} should hide overlapping labels`);
  }

  const sankeyOpt = widgetToEChartsOption(widgets.sankey);
  assert.equal(sankeyOpt.series[0].emphasis?.focus, 'adjacency');
  const topoOpt = widgetToEChartsOption(widgets.topology);
  assert.equal(topoOpt.series[0].emphasis?.focus, 'adjacency');
  const treemapOpt = widgetToEChartsOption(widgets.treemap);
  assert.equal(treemapOpt.series[0].breadcrumb?.show, true);
});

test('renderEChartsSvg produces valid SVG strings for sankey, treemap, sunburst, radar, and heatmap', () => {
  const cases = [
    {
      type: 'sankey',
      w: 320,
      h: 200,
      nodes: [{ id: 'solar', label: 'Solar' }, { id: 'home', label: 'Home' }],
      links: [{ source: 'solar', target: 'home', value: 40 }],
    },
    {
      type: 'treemap',
      w: 320,
      h: 200,
      items: [{ label: 'Logs', value: 50 }, { label: 'Cache', value: 20 }],
    },
    {
      type: 'sunburst',
      w: 240,
      h: 240,
      items: [{ label: 'Core', value: 60, children: [{ label: 'User', value: 40 }, { label: 'Sys', value: 20 }] }],
    },
    {
      type: 'radar',
      w: 240,
      h: 240,
      axes: ['CPU', 'RAM', 'Disk', 'Net'],
      series: [{ label: 'Node A', values: [80, 65, 40, 90] }],
    },
    {
      type: 'heatmap',
      w: 260,
      h: 180,
      matrix: [[10, 40, 80], [20, 60, 95]],
    },
  ];

  for (const widget of cases) {
    const svg = renderEChartsSvg(widget);
    assert.ok(svg.startsWith('<svg '), `${widget.type} should start with <svg`);
    assert.ok(svg.trimEnd().endsWith('</svg>'), `${widget.type} should end with </svg>`);
  }
});
