import { useEffect, useMemo, useRef, useState } from 'react';
import * as echarts from 'echarts';
import type { EChartsOption } from 'echarts';

export const OZMA_PALETTE = [
  '#5b6fff',
  '#3ecf8e',
  '#f0b94a',
  '#38bdf8',
  '#a78bfa',
  '#f26464',
] as const;

export type OzmaChartKind =
  | 'sankey'
  | 'treemap'
  | 'radial_treemap'
  | 'sunburst'
  | 'donut'
  | 'pie'
  | 'heatmap'
  | 'radar'
  | 'area'
  | 'scatter'
  | 'topology'
  | 'waterfall'
  | 'candlestick';

export interface OzmaNodeItem {
  id?: string;
  name?: string;
  label?: string;
  value?: number;
  x?: number;
  y?: number;
  color?: string;
  category?: string | number;
  symbolSize?: number;
}

export interface OzmaLinkItem {
  source?: string;
  from?: string;
  target?: string;
  to?: string;
  value?: number;
  weight?: number;
  color?: string;
  width?: number;
  label?: string;
}

export interface OzmaHierarchyItem {
  name?: string;
  label?: string;
  value?: number;
  size?: number;
  count?: number;
  color?: string;
  children?: OzmaHierarchyItem[];
}

export interface OzmaWaterfallStep {
  label?: string;
  name?: string;
  delta?: number;
  value?: number;
  total?: boolean;
  color?: string;
}

export interface OzmaRadarAxis {
  label?: string;
  name?: string;
  min?: number;
  max?: number;
}

export interface OzmaSeriesItem {
  name?: string;
  label?: string;
  color?: string;
  values: number[];
}

export type OzmaScatterPoint =
  | [number, number]
  | {
      x: number;
      y: number;
      r?: number;
      size?: number;
      label?: string;
      name?: string;
      color?: string;
    };

export type OzmaCandleItem =
  | [number, number, number, number]
  | {
      label?: string;
      name?: string;
      open?: number;
      o?: number;
      high?: number;
      h?: number;
      low?: number;
      l?: number;
      close?: number;
      c?: number;
    };

export type OzmaHeatmapCell = number | { value: number; label?: string };

export interface OzmaChartSpec {
  kind: OzmaChartKind;
  title?: string;
  subtitle?: string;
  unit?: string;
  min?: number;
  max?: number;
  color?: string;
  palette?: string[];
  nodes?: Array<OzmaNodeItem | string>;
  links?: OzmaLinkItem[];
  edges?: OzmaLinkItem[];
  flows?: OzmaLinkItem[];
  items?: Array<OzmaHierarchyItem | number>;
  segments?: Array<OzmaHierarchyItem | number>;
  slices?: Array<OzmaHierarchyItem | number>;
  rings?: Array<Array<OzmaHierarchyItem | number>>;
  steps?: Array<OzmaWaterfallStep | number>;
  matrix?: OzmaHeatmapCell[][];
  cols?: number;
  columns?: number;
  xLabels?: string[];
  yLabels?: string[];
  axes?: Array<string | OzmaRadarAxis>;
  labels?: string[];
  series?: OzmaSeriesItem[];
  points?: OzmaScatterPoint[];
  candles?: OzmaCandleItem[];
  bars?: OzmaCandleItem[];
  values?: unknown[];
  data?: unknown[];
}

interface TableModel {
  columns: string[];
  rows: Array<Array<string | number>>;
}

const AXIS_STYLE = {
  axisLine: { lineStyle: { color: '#3f3f46' } },
  axisTick: { lineStyle: { color: '#3f3f46' } },
  axisLabel: { color: '#a1a1aa', fontSize: 11 },
  splitLine: { lineStyle: { color: '#27272a' } },
};

function finiteNum(val: unknown, fallback = 0): number {
  const n = typeof val === 'number' ? val : Number(val);
  return Number.isFinite(n) ? n : fallback;
}

function itemLabel(item: unknown, fallback: string): string {
  if (typeof item === 'string') return item;
  if (item && typeof item === 'object') {
    const obj = item as Record<string, unknown>;
    const raw = obj.label ?? obj.name ?? obj.id;
    if (typeof raw === 'string' && raw.length > 0) return raw;
  }
  return fallback;
}

function getPalette(spec: OzmaChartSpec): string[] {
  if (spec.palette && spec.palette.length > 0) return spec.palette;
  return [...OZMA_PALETTE];
}

function toHierarchyNodes(
  raw: unknown[] | undefined,
  palette: string[],
  depth = 0,
): Array<{ name: string; value?: number; itemStyle?: { color: string }; children?: ReturnType<typeof toHierarchyNodes> }> {
  if (!Array.isArray(raw)) return [];
  return raw.map((entry, idx) => {
    if (typeof entry === 'number') {
      return {
        name: `Item ${idx + 1}`,
        value: Math.max(0, finiteNum(entry, 0)),
        itemStyle: { color: palette[(idx + depth) % palette.length] },
      };
    }
    const obj = (entry ?? {}) as OzmaHierarchyItem;
    const name = itemLabel(obj, `Item ${idx + 1}`);
    const children = Array.isArray(obj.children) && obj.children.length > 0
      ? toHierarchyNodes(obj.children, palette, depth + 1)
      : undefined;
    const rawVal = obj.value ?? obj.size ?? obj.count;
    const value = rawVal !== undefined ? Math.max(0, finiteNum(rawVal, 0)) : undefined;
    const color = obj.color ?? palette[(idx + depth) % palette.length];
    return {
      name,
      ...(value !== undefined ? { value } : {}),
      itemStyle: { color },
      ...(children ? { children } : {}),
    };
  });
}

function toSliceData(spec: OzmaChartSpec, palette: string[]) {
  const raw = spec.segments ?? spec.slices ?? spec.items ?? spec.values ?? spec.data ?? [];
  if (!Array.isArray(raw)) return [];
  return raw.map((entry, idx) => {
    if (typeof entry === 'number') {
      return {
        name: spec.labels?.[idx] ?? `Slice ${idx + 1}`,
        value: Math.max(0, finiteNum(entry, 0)),
        itemStyle: { color: palette[idx % palette.length] },
      };
    }
    const obj = (entry ?? {}) as OzmaHierarchyItem;
    return {
      name: itemLabel(obj, spec.labels?.[idx] ?? `Slice ${idx + 1}`),
      value: Math.max(0, finiteNum(obj.value ?? obj.count ?? obj.size, 0)),
      itemStyle: { color: obj.color ?? palette[idx % palette.length] },
    };
  });
}

function extractSankeyOrTopology(spec: OzmaChartSpec, palette: string[]) {
  const rawNodes = Array.isArray(spec.nodes) ? spec.nodes : [];
  const rawLinks = spec.links ?? spec.edges ?? spec.flows ?? [];

  const nodes = rawNodes.map((n, idx) => {
    if (typeof n === 'string') {
      return {
        id: n,
        name: n,
        itemStyle: { color: palette[idx % palette.length] },
      };
    }
    const id = n.id ?? n.name ?? n.label ?? `n${idx}`;
    const name = n.label ?? n.name ?? id;
    return {
      id,
      name,
      ...(typeof n.value === 'number' ? { value: n.value } : {}),
      ...(typeof n.x === 'number' && typeof n.y === 'number' ? { x: n.x, y: n.y } : {}),
      ...(typeof n.symbolSize === 'number' ? { symbolSize: n.symbolSize } : {}),
      itemStyle: { color: n.color ?? palette[idx % palette.length] },
    };
  });

  const links = rawLinks
    .map((l) => {
      const source = l.source ?? l.from ?? '';
      const target = l.target ?? l.to ?? '';
      if (!source || !target) return null;
      return {
        source,
        target,
        value: Math.max(0, finiteNum(l.value ?? l.weight, 1)),
        ...(l.color || l.width
          ? {
              lineStyle: {
                ...(l.color ? { color: l.color } : {}),
                ...(typeof l.width === 'number' ? { width: l.width } : {}),
              },
            }
          : {}),
      };
    })
    .filter((x): x is NonNullable<typeof x> => x !== null);

  return { nodes, links };
}

function extractHeatmap(spec: OzmaChartSpec) {
  const raw = spec.matrix ?? spec.values ?? spec.data ?? [];
  let matrix: OzmaHeatmapCell[][] = [];
  if (Array.isArray(raw) && raw.length > 0 && Array.isArray(raw[0])) {
    matrix = raw as OzmaHeatmapCell[][];
  } else if (Array.isArray(raw) && raw.length > 0) {
    const cols = Math.max(1, spec.cols ?? spec.columns ?? Math.ceil(Math.sqrt(raw.length)));
    for (let r = 0; r < raw.length; r += cols) {
      matrix.push((raw as OzmaHeatmapCell[]).slice(r, r + cols));
    }
  }

  const rowCount = matrix.length;
  const colCount = matrix.reduce((m, row) => Math.max(m, row.length), 0);
  const xCats = spec.xLabels ?? Array.from({ length: colCount }, (_, i) => `C${i + 1}`);
  const yCats = spec.yLabels ?? Array.from({ length: rowCount }, (_, i) => `R${i + 1}`);

  const cells: Array<[number, number, number]> = [];
  let minVal = spec.min ?? Infinity;
  let maxVal = spec.max ?? -Infinity;

  matrix.forEach((row, r) => {
    row.forEach((cell, c) => {
      const v = typeof cell === 'number' ? finiteNum(cell, 0) : finiteNum(cell?.value, 0);
      cells.push([c, r, v]);
      if (spec.min === undefined) minVal = Math.min(minVal, v);
      if (spec.max === undefined) maxVal = Math.max(maxVal, v);
    });
  });

  if (!Number.isFinite(minVal)) minVal = 0;
  if (!Number.isFinite(maxVal) || maxVal <= minVal) maxVal = minVal + 1;

  return { xCats, yCats, cells, minVal, maxVal };
}

function extractWaterfall(spec: OzmaChartSpec, palette: string[]) {
  const raw = spec.steps ?? spec.items ?? spec.values ?? spec.data ?? [];
  const labels: string[] = [];
  const offsets: number[] = [];
  const bars: Array<{ value: number; itemStyle: { color: string } }> = [];
  const tableRows: Array<{ label: string; delta: number; start: number; end: number; isTotal: boolean }> = [];

  let running = 0;
  (Array.isArray(raw) ? raw : []).forEach((item, idx) => {
    const isObj = item !== null && typeof item === 'object';
    const step = (isObj ? item : { value: finiteNum(item, 0) }) as OzmaWaterfallStep;
    const isTotal = step.total === true;
    const delta = finiteNum(step.delta ?? step.value, 0);
    const start = isTotal ? 0 : running;
    const end = isTotal ? (step.value !== undefined ? finiteNum(step.value, running) : running) : running + delta;
    running = end;

    const label = itemLabel(step, spec.labels?.[idx] ?? `Step ${idx + 1}`);
    const defaultColor = isTotal ? palette[0] : delta >= 0 ? '#3ecf8e' : '#f26464';
    const color = step.color ?? defaultColor;
    const barMin = Math.min(start, end);
    const barHeight = Math.abs(end - start);

    labels.push(label);
    offsets.push(barMin);
    bars.push({ value: barHeight, itemStyle: { color } });
    tableRows.push({ label, delta: isTotal ? end : delta, start, end, isTotal });
  });

  return { labels, offsets, bars, tableRows };
}

function extractCandles(spec: OzmaChartSpec) {
  const raw = spec.candles ?? spec.bars ?? spec.values ?? spec.data ?? [];
  const labels: string[] = [];
  const ohlc: Array<[number, number, number, number]> = [];
  const tableRows: Array<{ label: string; open: number; high: number; low: number; close: number }> = [];

  (Array.isArray(raw) ? raw : []).forEach((item, idx) => {
    let open = NaN;
    let high = NaN;
    let low = NaN;
    let close = NaN;
    let label = spec.labels?.[idx] ?? `T${idx + 1}`;

    if (Array.isArray(item) && item.length >= 4) {
      [open, high, low, close] = item.map((v) => finiteNum(v, NaN));
    } else if (item && typeof item === 'object') {
      const obj = item as Exclude<OzmaCandleItem, [number, number, number, number]>;
      open = finiteNum(obj.open ?? obj.o, NaN);
      high = finiteNum(obj.high ?? obj.h, NaN);
      low = finiteNum(obj.low ?? obj.l, NaN);
      close = finiteNum(obj.close ?? obj.c, NaN);
      label = itemLabel(obj, label);
    }

    if ([open, high, low, close].every(Number.isFinite)) {
      const hi = Math.max(high, open, close, low);
      const lo = Math.min(low, open, close, high);
      labels.push(label);
      // ECharts candlestick data order: [open, close, lowest, highest]
      ohlc.push([open, close, lo, hi]);
      tableRows.push({ label, open, high: hi, low: lo, close });
    }
  });

  return { labels, ohlc, tableRows };
}

/**
 * Builds an ECharts option object for any supported Ozma visualization spec.
 */
export function buildOzmaEChartsOption(spec: OzmaChartSpec): EChartsOption {
  const palette = getPalette(spec);
  const baseTooltip = {
    confine: true,
    backgroundColor: '#18181b',
    borderColor: '#3f3f46',
    borderWidth: 1,
    textStyle: { color: '#f4f4f5', fontSize: 12 },
  };

  const baseOption: EChartsOption = {
    backgroundColor: 'transparent',
    color: palette,
    aria: {
      enabled: true,
      ...(spec.title ? { label: { description: spec.title } } : {}),
    },
    ...(spec.title
      ? {
          title: {
            text: spec.title,
            ...(spec.subtitle ? { subtext: spec.subtitle } : {}),
            left: 'left',
            textStyle: { color: '#f4f4f5', fontSize: 13, fontWeight: 600 },
            subtextStyle: { color: '#a1a1aa', fontSize: 11 },
          },
        }
      : {}),
    tooltip: { ...baseTooltip, trigger: 'item' },
  };

  switch (spec.kind) {
    case 'sankey': {
      const { nodes, links } = extractSankeyOrTopology(spec, palette);
      return {
        ...baseOption,
        series: [
          {
            type: 'sankey',
            data: nodes,
            links,
            emphasis: { focus: 'adjacency' },
            label: { color: '#f4f4f5', fontSize: 11 },
            labelLayout: { hideOverlap: true },
            lineStyle: { color: 'gradient', curveness: 0.5, opacity: 0.45 },
          },
        ],
      };
    }

    case 'treemap': {
      const raw = (spec.items ?? spec.nodes ?? spec.values ?? spec.data ?? []) as unknown[];
      return {
        ...baseOption,
        series: [
          {
            type: 'treemap',
            data: toHierarchyNodes(raw, palette),
            breadcrumb: {
              show: true,
              itemStyle: {
                color: '#27272a',
                borderColor: '#3f3f46',
                textStyle: { color: '#f4f4f5' },
              },
            },
            label: { show: true, color: '#f4f4f5', fontSize: 11 },
            labelLayout: { hideOverlap: true },
            itemStyle: { borderColor: '#18181b', borderWidth: 1.5, gapWidth: 1 },
          },
        ],
      };
    }

    case 'radial_treemap':
    case 'sunburst': {
      const raw = spec.rings
        ? spec.rings.map((ring, idx) => ({
            name: `Ring ${idx + 1}`,
            children: ring,
          }))
        : (spec.items ?? spec.nodes ?? spec.values ?? spec.data ?? []);
      const inner = spec.kind === 'radial_treemap' ? '18%' : '24%';
      return {
        ...baseOption,
        series: [
          {
            type: 'sunburst',
            radius: [inner, '88%'],
            data: toHierarchyNodes(raw as unknown[], palette),
            label: { rotate: 'radial', color: '#f4f4f5', fontSize: 11 },
            labelLayout: { hideOverlap: true },
            itemStyle: { borderColor: '#18181b', borderWidth: 1.5 },
          },
        ],
      };
    }

    case 'donut':
    case 'pie': {
      const data = toSliceData(spec, palette);
      return {
        ...baseOption,
        legend: {
          bottom: 0,
          textStyle: { color: '#a1a1aa', fontSize: 11 },
        },
        series: [
          {
            type: 'pie',
            radius: spec.kind === 'donut' ? ['50%', '76%'] : ['0%', '76%'],
            center: ['50%', '46%'],
            avoidLabelOverlap: true,
            data,
            label: { color: '#f4f4f5', fontSize: 11 },
            labelLayout: { hideOverlap: true },
            itemStyle: { borderColor: '#18181b', borderWidth: 1.5 },
          },
        ],
      };
    }

    case 'heatmap': {
      const { xCats, yCats, cells, minVal, maxVal } = extractHeatmap(spec);
      return {
        ...baseOption,
        grid: { top: spec.title ? 44 : 16, left: 48, right: 20, bottom: 52 },
        xAxis: { type: 'category', data: xCats, ...AXIS_STYLE },
        yAxis: { type: 'category', data: yCats, ...AXIS_STYLE },
        visualMap: {
          min: minVal,
          max: maxVal,
          calculable: false,
          orient: 'horizontal',
          left: 'center',
          bottom: 4,
          inRange: {
            color: ['#1e293b', palette[0], palette[2], palette[5] ?? '#f26464'],
          },
          textStyle: { color: '#a1a1aa', fontSize: 11 },
        },
        series: [
          {
            type: 'heatmap',
            data: cells,
            label: { show: false },
            labelLayout: { hideOverlap: true },
            emphasis: {
              itemStyle: { shadowBlur: 8, shadowColor: 'rgba(0, 0, 0, 0.5)' },
            },
          },
        ],
      };
    }

    case 'radar': {
      const rawAxes = spec.axes ?? spec.labels ?? [];
      const rawSeries = spec.series ?? (
        Array.isArray(spec.values ?? spec.data)
          ? [{ name: spec.title ?? 'Series', values: (spec.values ?? spec.data) as number[] }]
          : []
      );
      const axisCount = Math.max(rawAxes.length, rawSeries[0]?.values?.length ?? 0, 3);
      const indicator = Array.from({ length: axisCount }, (_, i) => {
        const ax = rawAxes[i];
        const name = itemLabel(ax, `Axis ${i + 1}`);
        const max = typeof ax === 'object' && ax !== null && typeof ax.max === 'number'
          ? ax.max
          : (spec.max ?? 100);
        return { name, max };
      });
      const radarData = rawSeries.map((s, idx) => ({
        name: s.label ?? s.name ?? `Series ${idx + 1}`,
        value: s.values,
        lineStyle: { color: s.color ?? palette[idx % palette.length] },
        itemStyle: { color: s.color ?? palette[idx % palette.length] },
        areaStyle: { opacity: 0.18 },
      }));

      return {
        ...baseOption,
        legend: rawSeries.length > 1
          ? { bottom: 0, textStyle: { color: '#a1a1aa', fontSize: 11 } }
          : undefined,
        radar: {
          indicator,
          axisName: { color: '#a1a1aa', fontSize: 11 },
          splitLine: { lineStyle: { color: '#3f3f46' } },
          splitArea: { show: false },
          axisLine: { lineStyle: { color: '#3f3f46' } },
        },
        series: [
          {
            type: 'radar',
            data: radarData,
            labelLayout: { hideOverlap: true },
          },
        ],
      };
    }

    case 'area': {
      const rawSeries = spec.series ?? (
        Array.isArray(spec.values ?? spec.data)
          ? [{ name: spec.title ?? 'Value', values: (spec.values ?? spec.data) as number[], color: spec.color }]
          : []
      );
      const maxLen = rawSeries.reduce((m, s) => Math.max(m, s.values.length), 0);
      const xCats = spec.labels ?? spec.xLabels ?? Array.from({ length: maxLen }, (_, i) => String(i + 1));

      return {
        ...baseOption,
        tooltip: { ...baseTooltip, trigger: 'axis' },
        grid: { top: spec.title ? 44 : 20, left: 48, right: 20, bottom: 32 },
        xAxis: { type: 'category', boundaryGap: false, data: xCats, ...AXIS_STYLE },
        yAxis: {
          type: 'value',
          ...(spec.min !== undefined ? { min: spec.min } : {}),
          ...(spec.max !== undefined ? { max: spec.max } : {}),
          ...AXIS_STYLE,
        },
        series: rawSeries.map((s, idx) => {
          const color = s.color ?? palette[idx % palette.length];
          return {
            name: s.label ?? s.name ?? `Series ${idx + 1}`,
            type: 'line',
            smooth: true,
            data: s.values,
            itemStyle: { color },
            lineStyle: { color, width: 2 },
            areaStyle: { color, opacity: 0.22 },
            labelLayout: { hideOverlap: true },
          };
        }),
      };
    }

    case 'scatter': {
      const raw = (spec.points ?? spec.values ?? spec.data ?? []) as OzmaScatterPoint[];
      const scatterData = raw.map((pt, idx) => {
        if (Array.isArray(pt)) {
          return {
            value: [finiteNum(pt[0], 0), finiteNum(pt[1], 0)],
            itemStyle: { color: palette[0] },
          };
        }
        return {
          name: pt.label ?? pt.name ?? `P${idx + 1}`,
          value: [finiteNum(pt.x, 0), finiteNum(pt.y, 0)],
          symbolSize: Math.max(6, finiteNum(pt.r ?? pt.size, 8)),
          itemStyle: { color: pt.color ?? palette[idx % palette.length] },
        };
      });

      return {
        ...baseOption,
        grid: { top: spec.title ? 44 : 20, left: 48, right: 20, bottom: 32 },
        xAxis: { type: 'value', ...AXIS_STYLE },
        yAxis: { type: 'value', ...AXIS_STYLE },
        series: [
          {
            type: 'scatter',
            data: scatterData,
            labelLayout: { hideOverlap: true },
          },
        ],
      };
    }

    case 'topology': {
      const { nodes, links } = extractSankeyOrTopology(spec, palette);
      const hasPositions = nodes.some((n) => typeof n.x === 'number' && typeof n.y === 'number');
      return {
        ...baseOption,
        series: [
          {
            type: 'graph',
            layout: hasPositions ? 'none' : 'circular',
            roam: true,
            symbolSize: 22,
            data: nodes,
            links,
            emphasis: { focus: 'adjacency' },
            label: { show: true, position: 'bottom', color: '#f4f4f5', fontSize: 11 },
            labelLayout: { hideOverlap: true },
            lineStyle: { color: '#71717a', width: 1.5, curveness: 0.15 },
          },
        ],
      };
    }

    case 'waterfall': {
      const { labels, offsets, bars } = extractWaterfall(spec, palette);
      return {
        ...baseOption,
        tooltip: { ...baseTooltip, trigger: 'axis', axisPointer: { type: 'shadow' } },
        grid: { top: spec.title ? 44 : 20, left: 48, right: 20, bottom: 32 },
        xAxis: { type: 'category', data: labels, ...AXIS_STYLE },
        yAxis: { type: 'value', ...AXIS_STYLE },
        series: [
          {
            name: 'Base',
            type: 'bar',
            stack: 'waterfall',
            silent: true,
            itemStyle: { borderColor: 'transparent', color: 'transparent' },
            emphasis: { itemStyle: { borderColor: 'transparent', color: 'transparent' } },
            data: offsets,
          },
          {
            name: 'Delta',
            type: 'bar',
            stack: 'waterfall',
            data: bars,
            label: { show: true, position: 'top', color: '#f4f4f5', fontSize: 10 },
            labelLayout: { hideOverlap: true },
          },
        ],
      };
    }

    case 'candlestick': {
      const { labels, ohlc } = extractCandles(spec);
      return {
        ...baseOption,
        tooltip: { ...baseTooltip, trigger: 'axis', axisPointer: { type: 'cross' } },
        grid: { top: spec.title ? 44 : 20, left: 48, right: 20, bottom: 32 },
        xAxis: { type: 'category', data: labels, ...AXIS_STYLE },
        yAxis: { type: 'value', scale: true, ...AXIS_STYLE },
        series: [
          {
            type: 'candlestick',
            data: ohlc,
            itemStyle: {
              color: '#3ecf8e',
              color0: '#f26464',
              borderColor: '#3ecf8e',
              borderColor0: '#f26464',
            },
            labelLayout: { hideOverlap: true },
          },
        ],
      };
    }
  }
}

function flattenHierarchyRows(
  items: unknown[],
  prefix = '',
  rows: Array<Array<string | number>> = [],
): Array<Array<string | number>> {
  for (let i = 0; i < items.length; i += 1) {
    const entry = items[i];
    if (typeof entry === 'number') {
      rows.push([prefix ? `${prefix} / Item ${i + 1}` : `Item ${i + 1}`, entry]);
    } else if (entry && typeof entry === 'object') {
      const obj = entry as OzmaHierarchyItem;
      const name = itemLabel(obj, `Item ${i + 1}`);
      const path = prefix ? `${prefix} / ${name}` : name;
      const val = obj.value ?? obj.size ?? obj.count;
      if (val !== undefined || !obj.children?.length) {
        rows.push([path, finiteNum(val, 0)]);
      }
      if (Array.isArray(obj.children) && obj.children.length > 0) {
        flattenHierarchyRows(obj.children, path, rows);
      }
    }
  }
  return rows;
}

function buildTableModel(spec: OzmaChartSpec): TableModel {
  const palette = getPalette(spec);
  switch (spec.kind) {
    case 'sankey':
    case 'topology': {
      const { nodes, links } = extractSankeyOrTopology(spec, palette);
      if (links.length > 0) {
        return {
          columns: ['Source', 'Target', 'Value'],
          rows: links.map((l) => [l.source, l.target, l.value]),
        };
      }
      return {
        columns: ['Node', 'Value'],
        rows: nodes.map((n) => [n.name, n.value ?? '—']),
      };
    }
    case 'treemap':
    case 'radial_treemap':
    case 'sunburst': {
      const raw = spec.rings
        ? spec.rings.map((ring, idx) => ({ name: `Ring ${idx + 1}`, children: ring }))
        : (spec.items ?? spec.nodes ?? spec.values ?? spec.data ?? []);
      return {
        columns: ['Item', 'Value'],
        rows: flattenHierarchyRows(raw as unknown[]),
      };
    }
    case 'donut':
    case 'pie': {
      const slices = toSliceData(spec, palette);
      return {
        columns: ['Segment', 'Value'],
        rows: slices.map((s) => [s.name, s.value]),
      };
    }
    case 'heatmap': {
      const { xCats, yCats, cells } = extractHeatmap(spec);
      return {
        columns: ['Row', 'Column', 'Value'],
        rows: cells.map(([c, r, v]) => [yCats[r] ?? `R${r + 1}`, xCats[c] ?? `C${c + 1}`, v]),
      };
    }
    case 'radar': {
      const rawAxes = spec.axes ?? spec.labels ?? [];
      const rawSeries = spec.series ?? (
        Array.isArray(spec.values ?? spec.data)
          ? [{ name: spec.title ?? 'Series', values: (spec.values ?? spec.data) as number[] }]
          : []
      );
      const axisNames = rawAxes.map((ax, i) => itemLabel(ax, `Axis ${i + 1}`));
      return {
        columns: ['Series', ...(axisNames.length > 0 ? axisNames : ['Values'])],
        rows: rawSeries.map((s, idx) => [
          s.label ?? s.name ?? `Series ${idx + 1}`,
          ...s.values,
        ]),
      };
    }
    case 'area': {
      const rawSeries = spec.series ?? (
        Array.isArray(spec.values ?? spec.data)
          ? [{ name: spec.title ?? 'Value', values: (spec.values ?? spec.data) as number[] }]
          : []
      );
      const maxLen = rawSeries.reduce((m, s) => Math.max(m, s.values.length), 0);
      const xCats = spec.labels ?? spec.xLabels ?? Array.from({ length: maxLen }, (_, i) => String(i + 1));
      return {
        columns: ['Point', ...rawSeries.map((s, i) => s.label ?? s.name ?? `Series ${i + 1}`)],
        rows: xCats.map((x, idx) => [x, ...rawSeries.map((s) => s.values[idx] ?? '—')]),
      };
    }
    case 'scatter': {
      const raw = (spec.points ?? spec.values ?? spec.data ?? []) as OzmaScatterPoint[];
      return {
        columns: ['Label', 'X', 'Y'],
        rows: raw.map((pt, idx) => {
          if (Array.isArray(pt)) return [`P${idx + 1}`, pt[0], pt[1]];
          return [pt.label ?? pt.name ?? `P${idx + 1}`, pt.x, pt.y];
        }),
      };
    }
    case 'waterfall': {
      const { tableRows } = extractWaterfall(spec, palette);
      return {
        columns: ['Step', 'Delta', 'Start', 'End'],
        rows: tableRows.map((r) => [r.label, r.delta, r.start, r.end]),
      };
    }
    case 'candlestick': {
      const { tableRows } = extractCandles(spec);
      return {
        columns: ['Period', 'Open', 'High', 'Low', 'Close'],
        rows: tableRows.map((r) => [r.label, r.open, r.high, r.low, r.close]),
      };
    }
  }
}

export interface OzmaChartWidgetProps {
  spec: OzmaChartSpec;
  height?: number | string;
  className?: string;
  defaultView?: 'chart' | 'table';
}

export default function OzmaChartWidget({
  spec,
  height = 320,
  className = '',
  defaultView = 'chart',
}: OzmaChartWidgetProps) {
  const [showTable, setShowTable] = useState(defaultView === 'table');
  const containerRef = useRef<HTMLDivElement | null>(null);
  const chartRef = useRef<echarts.ECharts | null>(null);

  const option = useMemo(() => buildOzmaEChartsOption(spec), [spec]);
  const table = useMemo(() => buildTableModel(spec), [spec]);

  useEffect(() => {
    if (showTable || !containerRef.current) return undefined;

    const el = containerRef.current;
    const instance = echarts.init(el, undefined, { renderer: 'canvas' });
    chartRef.current = instance;
    instance.setOption(option, { notMerge: true });

    const observer = new ResizeObserver(() => {
      instance.resize();
    });
    observer.observe(el);

    return () => {
      observer.disconnect();
      instance.dispose();
      chartRef.current = null;
    };
  }, [option, showTable]);

  const resolvedHeight = typeof height === 'number' ? `${height}px` : height;

  return (
    <div
      className={`bg-zinc-900/80 border border-zinc-700/80 rounded-lg p-3 flex flex-col gap-2 ${className}`}
    >
      <div className="flex items-center justify-between gap-2">
        <span className="text-xs font-medium text-zinc-300 truncate">
          {spec.title ?? spec.kind}
        </span>
        <button
          type="button"
          aria-pressed={showTable}
          onClick={() => setShowTable((prev) => !prev)}
          className="px-2.5 py-1 text-xs rounded-md bg-zinc-800 hover:bg-zinc-700 text-zinc-200 border border-zinc-700 transition-colors focus:outline-none focus:ring-2 focus:ring-emerald-400"
        >
          {showTable ? 'View as Chart' : 'View as Table (a11y)'}
        </button>
      </div>

      {showTable ? (
        <div
          className="overflow-auto rounded-md border border-zinc-800"
          style={{ maxHeight: resolvedHeight }}
        >
          <table className="w-full text-xs text-left">
            {spec.title && <caption className="sr-only">{spec.title}</caption>}
            <thead className="bg-zinc-800 text-zinc-300 uppercase">
              <tr>
                {table.columns.map((col) => (
                  <th key={col} scope="col" className="px-3 py-2 font-medium">
                    {col}
                  </th>
                ))}
              </tr>
            </thead>
            <tbody>
              {table.rows.map((row, rIdx) => (
                <tr
                  key={rIdx}
                  className={rIdx % 2 === 0 ? 'bg-zinc-900' : 'bg-zinc-800/40'}
                >
                  {row.map((cell, cIdx) => (
                    <td key={cIdx} className="px-3 py-2 text-zinc-200">
                      {String(cell)}
                    </td>
                  ))}
                </tr>
              ))}
              {table.rows.length === 0 && (
                <tr>
                  <td
                    colSpan={table.columns.length}
                    className="px-3 py-4 text-center text-zinc-500"
                  >
                    No data.
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      ) : (
        <div
          ref={containerRef}
          role="img"
          aria-label={spec.title ?? `${spec.kind} chart`}
          className="w-full"
          style={{ height: resolvedHeight }}
        />
      )}
    </div>
  );
}
