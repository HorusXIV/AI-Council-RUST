// The two charts of one provider: how fast single answers are, and how many requests run at the same time.
// They share the time axis but never an axis for values. Colours, line widths and fonts come from style.css.

import { el, svg } from "./el.js";
import { clock } from "./logic.js";

export const WIDTH = 520;
export const HEIGHT = 170;
export const MARGIN = { top: 14, right: 64, bottom: 24, left: 40 };

const PLOT_LEFT = MARGIN.left;
const PLOT_RIGHT = WIDTH - MARGIN.right;
const PLOT_TOP = MARGIN.top;
const PLOT_BOTTOM = HEIGHT - MARGIN.bottom;
const PLOT_WIDTH = PLOT_RIGHT - PLOT_LEFT;
const PLOT_HEIGHT = PLOT_BOTTOM - PLOT_TOP;
const CHARTS = new WeakMap();

const round1 = (n) => Math.round(n * 10) / 10;
const num = (n) => String(round1(n));
const whole = (n) => String(Math.round(n));

function xAt(index, count) {
  return count <= 1 ? PLOT_LEFT : PLOT_LEFT + (PLOT_WIDTH * index) / (count - 1);
}

function yAt(value, max) {
  return PLOT_BOTTOM - (value / max) * PLOT_HEIGHT;
}

function linePath(run, count, max) {
  return run
    .map(([index, value], i) => `${i ? "L" : "M"} ${num(xAt(index, count))} ${num(yAt(value, max))}`)
    .join(" ");
}

function areaPath(run, count, max) {
  const first = run[0];
  const last = run[run.length - 1];
  const start = `${num(xAt(first[0], count))} ${num(yAt(first[1], max))}`;
  const parts = [`M ${start}`];
  for (const [index, value] of run.slice(1)) {
    parts.push(`L ${num(xAt(index, count))} ${num(yAt(value, max))}`);
  }
  parts.push(`L ${num(xAt(last[0], count))} ${num(PLOT_BOTTOM)}`);
  parts.push(`L ${num(xAt(first[0], count))} ${num(PLOT_BOTTOM)}`);
  parts.push(`L ${start}`);
  return parts.join(" ");
}

function table(points) {
  const answered = points
    .filter((p) => p.answers > 0)
    .slice()
    .sort((a, b) => b.at - a.at);
  const value = (v) => (v === null || v === undefined ? "–" : whole(v));
  return el(
    "table",
    null,
    el(
      "thead",
      null,
      el(
        "tr",
        null,
        el("th", null, "Time"),
        el("th", { class: "number" }, "Tokens per second"),
        el("th", { class: "number" }, "Requests at the same time"),
        el("th", { class: "number" }, "Answers"),
      ),
    ),
    el(
      "tbody",
      null,
      answered.map((p) =>
        el(
          "tr",
          null,
          el("td", null, clock(p.at)),
          el("td", { class: "number" }, value(p.speed)),
          el("td", { class: "number" }, value(p.in_flight)),
          el("td", { class: "number" }, String(p.answers)),
        ),
      ),
    ),
  );
}

function buildFigure(index, points, config) {
  const { title, subtitle, field, color, reference, referenceName, area, what } = config;
  const count = points.length;
  const values = points.map((p) => p[field]);
  const max = Math.max(
    0,
    ...values.filter((v) => v !== null && v !== undefined),
    reference ?? 0,
  );
  const axis = ticks(max);
  const yMax = axis.at(-1);
  const referenceY = reference === null || reference === undefined ? null : yAt(reference, yMax);

  let latestIndex = -1;
  for (let i = count - 1; i >= 0; i--) {
    if (values[i] !== null && values[i] !== undefined) {
      latestIndex = i;
      break;
    }
  }
  const latest = latestIndex < 0 ? null : values[latestIndex];
  const label =
    latest === null ? `${title}: no data yet` : `${title}: latest ${whole(latest)}`;

  const marks = [];
  for (const tick of axis) {
    const y = round1(yAt(tick, yMax));
    marks.push(svg("line", { class: "grid", x1: PLOT_LEFT, y1: y, x2: PLOT_RIGHT, y2: y }));
    marks.push(svg("text", { x: PLOT_LEFT - 6, y: round1(y + 4), "text-anchor": "end" }, String(tick)));
  }
  if (referenceY !== null) {
    const y = round1(referenceY);
    marks.push(svg("line", { class: "reference", x1: PLOT_LEFT, y1: y, x2: PLOT_RIGHT, y2: y }));
    marks.push(
      svg("text", { x: PLOT_RIGHT + 6, y: round1(y + 4), "text-anchor": "start" }, `${referenceName} ${whole(reference)}`),
    );
  }

  const dotted = new Set();
  for (const run of runs(values)) {
    if (run.length === 1) {
      const [pointIndex, value] = run[0];
      dotted.add(pointIndex);
      marks.push(
        svg("circle", {
          class: "dot",
          cx: num(xAt(pointIndex, count)),
          cy: num(yAt(value, yMax)),
          r: 4,
          fill: color,
        }),
      );
      continue;
    }
    if (area) marks.push(svg("path", { class: "area", d: areaPath(run, count, yMax), fill: color }));
    marks.push(svg("path", { class: "line", d: linePath(run, count, yMax), stroke: color }));
  }

  if (latestIndex >= 0) {
    const cx = xAt(latestIndex, count);
    const cy = yAt(latest, yMax);
    if (!dotted.has(latestIndex)) {
      marks.push(svg("circle", { class: "dot", cx: num(cx), cy: num(cy), r: 4, fill: color }));
    }
    if (referenceY === null || Math.abs(cy - referenceY) >= 13) {
      marks.push(svg("text", { x: num(cx + 8), y: num(cy + 4), "text-anchor": "start" }, whole(latest)));
    }
  }

  const middle = Math.floor((count - 1) / 2);
  const times = [
    [points[0].at, PLOT_LEFT, "start"],
    [points[middle].at, round1((PLOT_LEFT + PLOT_RIGHT) / 2), "middle"],
    [points[count - 1].at, PLOT_RIGHT, "end"],
  ];
  for (const [at, x, anchor] of times) {
    marks.push(svg("text", { x: num(x), y: HEIGHT - 6, "text-anchor": anchor }, clock(at)));
  }
  marks.push(
    svg("rect", {
      class: "hit",
      x: PLOT_LEFT,
      y: PLOT_TOP,
      width: PLOT_WIDTH,
      height: PLOT_HEIGHT,
      "data-chart": String(index),
    }),
  );

  const figure = el(
    "figure",
    { class: "chart" },
    el("figcaption", null, el("h3", null, title), el("p", { class: "quiet" }, subtitle)),
    svg("svg", { viewBox: `0 0 ${WIDTH} ${HEIGHT}`, role: "img", "aria-label": label }, marks),
  );
  if (index === 1) {
    figure.append(el("details", null, el("summary", null, "Show as table"), table(points)));
  }
  CHARTS.set(figure, { field, max: yMax, color, what });
  return figure;
}

/** Clean, evenly spaced axis values from 0 to at least `max`: 3 to 6 of them, steps of 1, 2 or 5 times a power of ten,
 *  never smaller than 1. ticks(0) is [0, 1, 2]; ticks(8) is [0, 2, 4, 6, 8]; ticks(93) is [0, 20, 40, 60, 80, 100]. */
export function ticks(max) {
  for (let power = 1; ; power *= 10) {
    for (const multiplier of [1, 2, 5]) {
      const step = multiplier * power;
      const intervals = Math.max(2, Math.ceil(max / step));
      if (intervals <= 5) return Array.from({ length: intervals + 1 }, (_, i) => i * step);
    }
  }
}

/** The runs of neighbouring points that have a value, as arrays of [index, value]. Gaps stay gaps.
 *  runs([1, null, 2, 3]) is [[[0, 1]], [[2, 2], [3, 3]]] */
export function runs(values) {
  const result = [];
  let current = null;
  values.forEach((value, index) => {
    if (value === null || value === undefined) {
      current = null;
      return;
    }
    if (!current) {
      current = [];
      result.push(current);
    }
    current.push([index, value]);
  });
  return result;
}

/** Position of the pointer to the index of the nearest point: `x` in the units of the viewBox, `count` points spread
 *  evenly from the left to the right margin; clamped to 0 … count - 1. */
export function nearest(x, count) {
  if (count <= 1) return 0;
  const step = PLOT_WIDTH / (count - 1);
  return Math.min(count - 1, Math.max(0, Math.round((x - PLOT_LEFT) / step)));
}

/** Both charts for the points of one provider, as an array of two <figure class="chart">; empty without points.
 *  `provider` is the ProviderView of the same name or undefined.
 *
 *  1. "Tokens per second" with the subtitle "median of single answers, last hour": a line (class "line", stroke
 *     var(--series-1)) through the values of `speed`, one path per run; a run of one point is only a dot. A dashed
 *     line of class "reference" at `provider.normal_speed`, if there is one, labelled "normal 85" at its right end.
 *  2. "Requests at the same time" with the subtitle "most per minute, last hour": the same for `in_flight` in
 *     var(--series-2), with an area below the line (class "area") down to 0; the reference line is `provider.limit`,
 *     labelled "limit 12".
 *
 *  Each figure: a <figcaption> with the title in <h3> and the subtitle (class "quiet"); an <svg> with the viewBox
 *  0 0 WIDTH HEIGHT, role="img" and an aria-label that states title and latest value; horizontal lines of class "grid"
 *  at the ticks with their numbers left of the plot; three clock times below (first, middle, last point); a dot (class
 *  "dot", r 4, filled with the series colour) at the last value with that value written right of it, unless it would
 *  touch the label of the reference line (less than 13 units apart), then only the reference is labelled.
 *  The value axis covers the largest value and the reference line.
 *  Below the charts, inside the second figure, a <details> with the summary "Show as table": a table with Time,
 *  Tokens per second, Requests at the same time and Answers for the points that had answers, newest first.
 *
 *  Hover: a transparent <rect class="hit"> over the plot carries data-chart="<index of the figure>"; app.js calls
 *  `point` when the pointer moves over it. */
export function charts(points, provider) {
  if (!points.length) return [];
  const speed = buildFigure(0, points, {
    title: "Tokens per second",
    subtitle: "median of single answers, last hour",
    field: "speed",
    color: "var(--series-1)",
    reference: provider?.normal_speed ?? null,
    referenceName: "normal",
    area: false,
    what: "tokens per second",
  });
  const load = buildFigure(1, points, {
    title: "Requests at the same time",
    subtitle: "most per minute, last hour",
    field: "in_flight",
    color: "var(--series-2)",
    reference: provider?.limit ?? null,
    referenceName: "limit",
    area: true,
    what: "requests at the same time",
  });
  return [speed, load];
}

/** Shows the point nearest to `x` (viewBox units) in all `figures`, or hides it for null: a vertical line of class
 *  "hair" with a "dot" on the value in the svg, and a <div class="tip"> in the figure with the value in <strong>, what
 *  it is, the clock time and the number of answers ("no answers" without any). The tip stays inside the figure: it is
 *  placed left of the line when the line is in the right half. Repeated calls replace the previous marks. */
export function point(figures, points, x) {
  for (const figure of figures) {
    for (const mark of figure.querySelectorAll(".now")) mark.remove();
  }
  if (x === null || x === undefined || !points.length) return;

  const index = nearest(x, points.length);
  const p = points[index];
  const lineX = xAt(index, points.length);
  const right = lineX > WIDTH / 2;
  const side = right ? "right" : "left";
  const horizontal = right ? WIDTH - lineX : lineX;
  const answers = p.answers > 0 ? `${p.answers} ${p.answers === 1 ? "answer" : "answers"}` : "no answers";

  for (const figure of figures) {
    const meta = CHARTS.get(figure);
    if (!meta) continue;
    const value = p[meta.field];
    const cy = value === null || value === undefined ? PLOT_BOTTOM : yAt(value, meta.max);
    const svgNode = figure.querySelector("svg");
    svgNode.append(
      svg("line", { class: "hair now", x1: num(lineX), y1: PLOT_TOP, x2: num(lineX), y2: PLOT_BOTTOM }),
    );
    if (value !== null && value !== undefined) {
      svgNode.append(
        svg("circle", { class: "dot now", cx: num(lineX), cy: num(cy), r: 4, fill: meta.color }),
      );
    }
    const tip = el(
      "div",
      {
        class: "tip now",
        vars: {
          [side]: `${num((horizontal / WIDTH) * 100)}%`,
          top: `${num((cy / HEIGHT) * 100)}%`,
        },
      },
      el("strong", null, value === null || value === undefined ? "–" : whole(value)),
      ` ${meta.what}`,
      el("div", { class: "quiet" }, `${clock(p.at)}, ${answers}`),
    );
    figure.append(tip);
  }
}
