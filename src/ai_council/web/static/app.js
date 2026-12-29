// Asks for the state every two seconds and shows what changed. Everything visible is built in view.js and chart.js.

import * as chart from "./chart.js";
import { duration, needsYou } from "./logic.js";
import * as view from "./view.js";

const INTERVAL = 2000;
const KEY = new URLSearchParams(location.hash.slice(1)).get("key") ?? ""; // browsers send nothing behind the # to a server
const $ = (id) => document.getElementById(id);
const filter = { job: null, showEnded: false, showInternal: false };
const shown = new Map(); // what each part was last built from
let state = null;
let tag = "";
let open = null; // the task in the side panel
let offset = 0; // clock of the office minus clock of the browser, in seconds
let series = [];

const ask = (path, options = {}) => fetch(path, { ...options, headers: { ...options.headers, "X-Council-Key": KEY } });

/** Rebuild a part only if its data changed, so that text being written, focus and scrolling survive. */
function update(id, data, build) {
  const key = JSON.stringify(data);
  if (shown.get(id) === key) return;
  const target = $(id);
  if (target.contains(document.activeElement) && document.activeElement.matches("textarea") && document.activeElement.value) return;
  const scroll = target.scrollTop;
  const focused = target.contains(document.activeElement) ? { ...document.activeElement.dataset } : null;
  shown.set(id, key);
  target.replaceChildren(...[build()].flat().filter(Boolean));
  target.scrollTop = scroll;
  if (focused) {
    const same = [...target.querySelectorAll("button")].find((b) => JSON.stringify(b.dataset) === JSON.stringify(focused));
    same?.focus();
  }
}

function render() {
  const { office, jobs, tasks, workers, providers, speed, messages, events } = state;
  update("office", [office, tasks, workers], () => view.officeText(state));
  update("controls", office.state, () => view.controls(state));
  update("needs", needsYou(state), () => view.needs(state));
  update("jobs", [jobs, tasks, filter], () => view.jobs(state, filter.job));
  update("tasks", [tasks, workers.map((w) => [w.task_id, w.since]), filter], () => view.tasks(state, filter));
  update("workers", workers, () => view.workers(state));
  update("providers", providers, () => view.providers(state));
  update("messages", [messages, filter.job], () => view.messages(state, filter.job));
  update("events", [events, filter.job], () => view.events(state, filter.job));
  const measured = providers.filter((p) => speed[p.name]);
  update("charts", measured.map((p) => [speed[p.name], p.limit, p.normal_speed]), () => {
    series = [];
    return measured.flatMap((p) => {
      const figures = chart.charts(speed[p.name], p);
      figures.forEach((figure) => series.push({ figure, figures, points: speed[p.name] }));
      return figures;
    });
  });
  const waiting = needsYou(state);
  const count = waiting.tasks.length + waiting.questions.length;
  document.title = count ? `(${count}) AI-Council` : "AI-Council";
  tick();
}

function tick() {
  const at = Date.now() / 1000 + offset;
  for (const node of document.querySelectorAll("[data-since]")) node.textContent = duration(at - Number(node.dataset.since));
}

async function load() {
  const reply = await ask("api/state", { headers: tag ? { "If-None-Match": tag } : {}, cache: "no-store" });
  if (reply.status === 304) return;
  const body = await reply.json();
  if (!reply.ok) throw new Error(body.error);
  tag = reply.headers.get("ETag") ?? "";
  state = body;
  offset = state.now - Date.now() / 1000;
  render();
  if (open) await showTask(open);
}

async function poll() {
  try {
    await load();
    document.body.classList.remove("lost");
  } catch (error) {
    tag = "";
    shown.delete("office");
    $("office").textContent = error instanceof TypeError ? "The page's program does not answer. Start `ai-council web` again." : error.message;
  }
  setTimeout(poll, document.hidden ? 5 * INTERVAL : INTERVAL);
}

async function showTask(id) {
  const reply = await ask(`api/task/${encodeURIComponent(id)}`);
  const found = await reply.json();
  if (!reply.ok) return notice(found.error);
  open = id;
  const panel = $("detail");
  if (!panel.open) {
    shown.delete("detail");
    panel.showModal();
    panel.scrollTop = 0;
  }
  update("detail", found, () => view.detail(found));
  tick();
}

async function post(path, body) {
  const reply = await ask(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const said = await reply.json();
  notice(said.message ?? said.error);
  tag = "";
  await load();
  return reply.ok;
}

let hide = 0;
function notice(text) {
  $("notice").textContent = text;
  $("notice").hidden = false;
  clearTimeout(hide);
  hide = setTimeout(() => ($("notice").hidden = true), 6000);
}

const CONFIRM = {
  stop: "End all agents and checks at once? Unfinished turns are lost; the work goes on from there after a resume.",
  cancel: "Cancel this for good?",
  reject: "Reject this change for good?",
};

async function click(button) {
  const { action, id, open: task, job, write, to, reply, close } = button.dataset;
  if (action) {
    if (!CONFIRM[action] || confirm(CONFIRM[action])) await post("api/action", { action, id: id ?? "" });
  } else if (task) {
    await showTask(task);
  } else if (job !== undefined) {
    filter.job = job || null;
    render();
  } else if (write) {
    const text = button.closest(".compose").querySelector("textarea");
    if (!text.value.trim()) return text.focus();
    const body = text.value;
    text.value = "";
    if (!(await post("api/message", { task: write, to, body, reply_to: reply ?? "" }))) text.value = body;
  } else if (close !== undefined) {
    $("detail").close();
  }
}

document.addEventListener("click", (event) => {
  const button = event.target.closest("button");
  if (button) click(button).catch((error) => notice(error.message));
  else if (event.target === $("detail")) $("detail").close();
});
$("detail").addEventListener("close", () => (open = null));
for (const [id, name] of [["show-ended", "showEnded"], ["show-internal", "showInternal"]]) {
  $(id).addEventListener("change", (event) => {
    filter[name] = event.target.checked;
    if (state) render();
  });
}
for (const type of ["pointermove", "pointerleave"]) {
  $("charts").addEventListener(type, (event) => {
    const hit = event.target.closest?.(".hit");
    for (const { figure, figures, points } of series) {
      if (hit && figure.contains(hit)) {
        const box = figure.querySelector("svg").getBoundingClientRect();
        chart.point(figures, points, ((event.clientX - box.left) / box.width) * chart.WIDTH);
      } else if (!hit) {
        chart.point([figure], points, null);
      }
    }
  }, true);
}

addEventListener("hashchange", () => location.reload()); // another key in the same tab
setInterval(tick, 1000);
poll();
