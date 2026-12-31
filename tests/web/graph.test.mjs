import assert from "node:assert/strict";
import { test } from "node:test";

import { box } from "./dom.mjs";
import { sample } from "./sample.mjs";

const graph = await import("../../src/ai_council/web/static/graph.js");

test("layout places dependencies into topological layers left-to-right", () => {
  const tasks = [
    { id: "a", title: "Base", state: "COMPLETED", kind: "implement", depends_on: [], created_at: 1 },
    { id: "b", title: "Models", state: "RUNNING", kind: "implement", depends_on: ["a"], created_at: 2 },
    { id: "c", title: "Config", state: "REVIEWING", kind: "implement", depends_on: ["a"], created_at: 3 },
    { id: "d", title: "CLI", state: "WAITING_DEPENDENCY", kind: "implement", depends_on: ["b", "c"], created_at: 4 },
    { id: "r", title: "Review: Base", state: "COMPLETED", kind: "review", depends_on: [], created_at: 5 },
    { id: "x", title: "Dropped", state: "CANCELLED", kind: "implement", depends_on: ["a"], created_at: 6 },
  ];
  const g = graph.layout(tasks);
  assert.equal(g.layers, 3);
  assert.equal(g.nodes.length, 4); // excludes internal review and cancelled task
  assert.equal(g.edges.length, 4);
  const cols = Object.fromEntries(g.nodes.map((n) => [n.task.id, n.col]));
  assert.deepEqual(cols, { a: 0, b: 1, c: 1, d: 2 });
  assert.ok(g.width > 600 && g.height > 100);
});

test("lineage finds both upstream dependencies and downstream dependents", () => {
  const edges = [
    { fromId: "a", toId: "b" },
    { fromId: "b", toId: "d" },
    { fromId: "a", toId: "c" },
    { fromId: "x", toId: "y" },
  ];
  assert.deepEqual([...graph.lineage(edges, "b")].sort(), ["a", "b", "d"]);
  assert.deepEqual([...graph.lineage(edges, "x")].sort(), ["x", "y"]);
});

test("dependencyGraph renders interactive SVG nodes and edges for the active job", () => {
  const state = sample();
  const found = box(graph.dependencyGraph(state, null));
  assert.ok(found.querySelector(".dag-svg"));
  const nodes = found.querySelectorAll(".dag-node");
  assert.equal(nodes.length, 5); // j-1 non-internal tasks
  assert.equal(found.querySelectorAll(".dag-edge").length, 1); // t-6 depends on t-1
  assert.ok(nodes.some((n) => n.attrs["data-open"] === "t-6"));
  assert.ok(found.textContent.includes("shop · 5 tasks · 2 layers · 1 dependency"));
  assert.equal(box(graph.dependencyGraph({ ...state, jobs: [] }, null)).textContent, "No jobs yet.");
});
