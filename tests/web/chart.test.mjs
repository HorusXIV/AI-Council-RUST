import assert from "node:assert/strict";
import { test } from "node:test";

import "./dom.mjs";
import { points, sample } from "./sample.mjs";

const chart = await import("../../src/ai_council/web/static/chart.js");
const provider = sample().providers[0];
const { WIDTH, HEIGHT, MARGIN } = chart;
const inside = (x, y) => x >= MARGIN.left - 0.5 && x <= WIDTH - MARGIN.right + 0.5 && y >= MARGIN.top - 0.5 && y <= HEIGHT - MARGIN.bottom + 0.5;

test("axis values are clean", () => {
  assert.deepEqual(chart.ticks(0), [0, 1, 2]);
  assert.deepEqual(chart.ticks(3), [0, 1, 2, 3]);
  assert.deepEqual(chart.ticks(8), [0, 2, 4, 6, 8]);
  assert.deepEqual(chart.ticks(93), [0, 20, 40, 60, 80, 100]);
  for (let max = 0; max < 3000; max += 7) {
    const t = chart.ticks(max);
    assert.ok(t.length >= 3 && t.length <= 6 && t.at(-1) >= max, `${max}: ${t}`);
  }
});

test("gaps stay gaps", () => {
  assert.deepEqual(chart.runs([1, null, 2, 3]), [[[0, 1]], [[2, 2], [3, 3]]]);
  assert.deepEqual(chart.runs([null, null]), []);
  assert.deepEqual(chart.runs([0, 0]), [[[0, 0], [1, 0]]]);
});

test("the nearest point is found, also outside the plot", () => {
  assert.equal(chart.nearest(MARGIN.left, 6), 0);
  assert.equal(chart.nearest(-50, 6), 0);
  assert.equal(chart.nearest(9999, 6), 5);
  const step = (WIDTH - MARGIN.left - MARGIN.right) / 5;
  assert.equal(chart.nearest(MARGIN.left + 2.4 * step, 6), 2);
  assert.equal(chart.nearest(100, 1), 0);
});

test("two charts with one axis each", () => {
  const figures = chart.charts(points(), provider);
  assert.deepEqual(figures.map((f) => [f.tag, f.classes[0], f.querySelector("h3").textContent]),
    [["figure", "chart", "Tokens per second"], ["figure", "chart", "Requests at the same time"]]);
  const [speed, load] = figures;
  assert.equal(speed.querySelector("svg").attrs.viewBox, `0 0 ${WIDTH} ${HEIGHT}`);
  assert.ok(speed.querySelector("svg").attrs["aria-label"].includes("85"));
  assert.equal(speed.querySelectorAll(".line").length, 2); // the gap divides the line
  assert.ok(speed.querySelectorAll(".line").every((l) => l.attrs.stroke === "var(--series-1)"));
  assert.ok(load.querySelectorAll(".line").every((l) => l.attrs.stroke === "var(--series-2)"));
  assert.ok(load.querySelectorAll(".area").length >= 1);
  assert.equal(speed.querySelectorAll(".area").length, 0);
  const labels = figures.map((f) => f.querySelectorAll("text").map((t) => t.textContent));
  assert.ok(labels[0].includes("normal 92") && labels[1].includes("limit 12"));
  assert.deepEqual(figures.map((f) => f.querySelectorAll(".reference").length), [1, 1]);
  assert.deepEqual(figures.map((f) => f.querySelector(".hit").attrs["data-chart"]), ["0", "1"]);
  for (const figure of figures) {
    for (const dot of figure.querySelectorAll(".dot")) assert.ok(inside(Number(dot.attrs.cx), Number(dot.attrs.cy)));
    for (const line of figure.querySelectorAll(".line")) {
      const numbers = line.attrs.d.match(/-?\d+(\.\d+)?/g).map(Number);
      assert.equal(numbers.length % 2, 0);
      for (let i = 0; i < numbers.length; i += 2) assert.ok(inside(numbers[i], numbers[i + 1]), line.attrs.d);
    }
  }
});

test("the table holds every value, newest first", () => {
  const [, load] = chart.charts(points(), provider);
  assert.equal(load.querySelector("summary").textContent, "Show as table");
  const rows = load.querySelector("table").querySelectorAll("tr").slice(1).map((r) => r.querySelectorAll("td").map((d) => d.textContent));
  assert.deepEqual(rows.map((r) => r.slice(1)), [["85", "9", "18"], ["80", "11", "22"], ["92", "8", "16"], ["90", "4", "8"]]);
});

test("nothing to draw is no problem", () => {
  assert.deepEqual(chart.charts([], provider), []);
  const quiet = points().map((p) => ({ ...p, speed: null, in_flight: 0, answers: 0 }));
  const [speed] = chart.charts(quiet, undefined);
  assert.equal(speed.querySelectorAll(".line").length, 0);
  assert.equal(speed.querySelectorAll(".reference").length, 0);
  assert.equal(chart.charts([points()[1]], provider).length, 2);
});

test("the pointer shows one moment in both charts", () => {
  const data = points();
  const figures = chart.charts(data, provider);
  const dots = figures.map((f) => f.querySelectorAll(".dot").length);
  chart.point(figures, data, WIDTH - MARGIN.right);
  chart.point(figures, data, MARGIN.left + (WIDTH - MARGIN.left - MARGIN.right) / 5);
  assert.deepEqual(figures.map((f) => f.querySelectorAll(".hair").length), [1, 1]);
  const tips = figures.map((f) => f.querySelectorAll(".tip"));
  assert.deepEqual(tips.map((t) => t.length), [1, 1]);
  assert.equal(tips[0][0].querySelector("strong").textContent, "90");
  assert.ok(tips[0][0].textContent.includes("8 answers"));
  assert.equal(tips[1][0].querySelector("strong").textContent, "4");
  chart.point(figures, data, MARGIN.left);
  assert.ok(figures[0].querySelector(".tip").textContent.includes("no answers"));
  chart.point(figures, data, null);
  assert.deepEqual(figures.map((f) => f.querySelectorAll(".hair").length + f.querySelectorAll(".tip").length), [0, 0]);
  assert.deepEqual(figures.map((f) => f.querySelectorAll(".dot").length), dots);
});
