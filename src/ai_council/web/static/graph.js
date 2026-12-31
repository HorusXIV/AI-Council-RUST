// Hierarchical dependency graph (left-to-right layered SVG DAG) for a job's tasks.
// Pure layout + SVG construction via el()/svg(), no external libraries.

import { el, svg } from "./el.js";
import { activeReview, internal, plural, taskStatus } from "./logic.js";

const NODE_W = 208;
const NODE_H = 48;
const COL_GAP = 56;
const ROW_GAP = 14;
const PAD_X = 16;
const PAD_Y = 34;

const truncate = (text, max) => (text.length > max ? `${text.slice(0, max - 1)}…` : text);

/** Compute topological layers, node coordinates, and edges for a list of tasks. */
export function layout(tasks) {
  const nodes = tasks.filter((t) => !internal(t) && t.state !== "CANCELLED");
  if (!nodes.length) return { nodes: [], edges: [], layers: 0, width: 0, height: 0 };

  const byId = new Map(nodes.map((t) => [t.id, t]));
  const depth = new Map();
  const visiting = new Set();

  const layerOf = (id) => {
    if (depth.has(id)) return depth.get(id);
    if (visiting.has(id)) return 0; // guard against malformed cyclic input
    visiting.add(id);
    const task = byId.get(id);
    const parents = (task?.depends_on ?? []).filter((d) => byId.has(d));
    const value = parents.length ? 1 + Math.max(...parents.map(layerOf)) : 0;
    visiting.delete(id);
    depth.set(id, value);
    return value;
  };
  for (const t of nodes) layerOf(t.id);

  const columns = new Map();
  for (const t of nodes) {
    const col = depth.get(t.id) ?? 0;
    if (!columns.has(col)) columns.set(col, []);
    columns.get(col).push(t);
  }

  const maxCol = Math.max(...columns.keys());
  const rowIndex = new Map();
  const placed = [];

  for (let col = 0; col <= maxCol; col++) {
    const group = columns.get(col) ?? [];
    if (col === 0) {
      group.sort((a, b) => a.created_at - b.created_at || a.id.localeCompare(b.id));
    } else {
      // Barycenter ordering: place each node near the average vertical index of its upstream dependencies.
      const center = (t) => {
        const ps = (t.depends_on ?? []).filter((d) => rowIndex.has(d));
        return ps.length ? ps.reduce((sum, d) => sum + rowIndex.get(d), 0) / ps.length : 1e9;
      };
      group.sort((a, b) => center(a) - center(b) || a.created_at - b.created_at || a.id.localeCompare(b.id));
    }
    group.forEach((task, row) => {
      rowIndex.set(task.id, row);
      placed.push({
        task,
        col,
        row,
        x: PAD_X + col * (NODE_W + COL_GAP),
        y: PAD_Y + row * (NODE_H + ROW_GAP),
      });
    });
  }

  const posById = new Map(placed.map((p) => [p.task.id, p]));
  const edges = [];
  for (const p of placed) {
    for (const depId of p.task.depends_on ?? []) {
      const from = posById.get(depId);
      if (from) edges.push({ from, to: p, fromId: depId, toId: p.task.id });
    }
  }

  const maxRows = Math.max(...[...columns.values()].map((g) => g.length));
  const width = PAD_X * 2 + (maxCol + 1) * NODE_W + maxCol * COL_GAP;
  const height = PAD_Y + maxRows * NODE_H + Math.max(0, maxRows - 1) * ROW_GAP + 16;
  return { nodes: placed, edges, layers: maxCol + 1, width, height };
}

/** Collect transitive upstream and downstream task IDs for interactive highlight on hover/focus. */
export function lineage(edges, rootId) {
  const up = new Map();
  const down = new Map();
  for (const e of edges) {
    if (!up.has(e.toId)) up.set(e.toId, []);
    up.get(e.toId).push(e.fromId);
    if (!down.has(e.fromId)) down.set(e.fromId, []);
    down.get(e.fromId).push(e.toId);
  }
  const related = new Set([rootId]);
  const walk = (adj) => {
    const stack = [rootId];
    while (stack.length) {
      const cur = stack.pop();
      for (const nxt of adj.get(cur) ?? []) {
        if (!related.has(nxt)) {
          related.add(nxt);
          stack.push(nxt);
        }
      }
    }
  };
  walk(up);
  walk(down);
  return related;
}

/** Render the hierarchical dependency graph for the selected job (or the newest job with tasks). */
export function dependencyGraph(state, jobId = null) {
  const targetJob = jobId
    ? state.jobs.find((j) => j.id === jobId)
    : state.jobs.find((j) => j.state === "ACTIVE") ?? state.jobs[0] ?? null;
  if (!targetJob) return el("p", { class: "empty" }, "No jobs yet.");

  const jobTasks = state.tasks.filter((t) => t.job_id === targetJob.id);
  const g = layout(jobTasks);
  if (!g.nodes.length) return el("p", { class: "empty" }, "No tasks to graph for this job.");

  const edgeNodes = g.edges.map((e) => {
    const x1 = e.from.x + NODE_W;
    const y1 = e.from.y + NODE_H / 2;
    const x2 = e.to.x;
    const y2 = e.to.y + NODE_H / 2;
    const dx = Math.max(24, (x2 - x1) * 0.45);
    const d = `M ${x1} ${y1} C ${x1 + dx} ${y1}, ${x2 - dx} ${y2}, ${x2} ${y2}`;
    const cls = e.from.task.state === "COMPLETED" ? "dag-edge done" : "dag-edge";
    return svg("path", { class: cls, d, "data-from": e.fromId, "data-to": e.toId });
  });

  const colHeaders = Array.from({ length: g.layers }, (_, col) =>
    svg("text", { class: "dag-col", x: PAD_X + col * (NODE_W + COL_GAP) + 2, y: 18 }, `L${col + 1}`),
  );

  const taskNodes = g.nodes.map(({ task, x, y }) => {
    const status = taskStatus(task, jobTasks);
    const review = activeReview(task, jobTasks);
    const who = review ? review.agent_id : (task.state === "REVIEWING" ? null : task.agent_id);
    const meta = [status.text, who].filter(Boolean).join(" · ");
    return svg("g", {
      class: `dag-node ${status.tone}`,
      transform: `translate(${x}, ${y})`,
      "data-open": task.id,
      "data-node": task.id,
      role: "button",
      tabindex: "0",
      "aria-label": `${task.title} (${status.text})`,
    },
      svg("title", null, `${task.title}\n${meta}`),
      svg("rect", { class: "dag-box", width: NODE_W, height: NODE_H, rx: 5, ry: 5 }),
      svg("rect", { class: `dag-bar ${status.tone}`, width: 3, height: NODE_H - 10, x: 1, y: 5, rx: 1.5 }),
      svg("text", { class: "dag-title", x: 12, y: 20 }, truncate(task.title, 26)),
      svg("text", { class: "dag-meta", x: 12, y: 37 }, truncate(meta, 30)),
    );
  });

  const graphic = svg("svg", {
    class: "dag-svg",
    width: g.width,
    height: g.height,
    viewBox: `0 0 ${g.width} ${g.height}`,
    role: "img",
    "aria-label": `Dependency graph for ${targetJob.project} with ${g.nodes.length} tasks across ${g.layers} layers`,
  }, colHeaders, svg("g", { class: "dag-edges" }, edgeNodes), svg("g", { class: "dag-nodes" }, taskNodes));

  return el("div", { class: "dag-wrap" },
    el("div", { class: "dag-bar-info" },
      el("span", { class: "quiet" },
        `${targetJob.project} · ${plural(g.nodes.length, "task")} · ${plural(g.layers, "layer")} · ${plural(g.edges.length, "dependency", "dependencies")}`),
      el("span", { class: "dag-legend quiet" },
        el("span", { class: "state good" }, "Done"),
        el("span", { class: "state busy" }, "Active"),
        el("span", { class: "state wait" }, "Waiting"),
        el("span", { class: "state bad" }, "Needs look"),
      ),
    ),
    el("div", { class: "dag-scroll", tabindex: "0" }, graphic),
  );
}

/** Toggle lineage highlight classes on an existing rendered graph container. */
export function highlight(container, nodeId) {
  const allNodes = container.querySelectorAll(".dag-node");
  const allEdges = container.querySelectorAll(".dag-edge");
  if (!nodeId) {
    for (const n of allNodes) { n.classList.remove("dim", "lit"); }
    for (const e of allEdges) { e.classList.remove("dim", "lit"); }
    return;
  }
  const edges = [...allEdges].map((e) => ({ fromId: e.getAttribute("data-from"), toId: e.getAttribute("data-to") }));
  const related = lineage(edges, nodeId);
  for (const n of allNodes) {
    const id = n.getAttribute("data-node");
    n.classList.toggle("lit", related.has(id));
    n.classList.toggle("dim", !related.has(id));
  }
  for (const e of allEdges) {
    const hit = related.has(e.getAttribute("data-from")) && related.has(e.getAttribute("data-to"));
    e.classList.toggle("lit", hit);
    e.classList.toggle("dim", !hit);
  }
}
