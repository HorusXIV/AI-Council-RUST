// Asks for the state every two seconds and shows what changed. Everything visible is built in view.js, chart.js and graph.js.

import * as chart from "./chart.js";
import * as graph from "./graph.js";
import { duration, ended, internal, needsYou, pipeline } from "./logic.js";
import * as view from "./view.js";

const INTERVAL = 2000;
const KEY = new URLSearchParams(location.hash.slice(1)).get("key") ?? ""; // browsers send nothing behind the # to a server
const $ = (id) => document.getElementById(id);
const TABS = ["overview", "tasks", "chat", "settings"];
const savedTab = (() => {
  try { return TABS.includes(sessionStorage.getItem("aic_tab")) ? sessionStorage.getItem("aic_tab") : "overview"; }
  catch { return "overview"; }
})();
const filter = { job: null, showEnded: false, showInternal: false, chatMode: "all", tab: savedTab };
const shown = new Map(); // what each part was last built from
let state = null;
let tag = "";
let open = null; // the task in the side panel
let offset = 0; // clock of the office minus clock of the browser, in seconds
let series = [];
let settingsData = null;

const ask = (path, options = {}) => fetch(path, { ...options, headers: { ...options.headers, "X-Council-Key": KEY } });

function setTab(name) {
  if (!TABS.includes(name)) return;
  filter.tab = name;
  try { sessionStorage.setItem("aic_tab", name); } catch {}
  for (const t of TABS) {
    const btn = $(`t-${t}`);
    const panel = $(`panel-${t}`);
    const active = t === name;
    if (btn) btn.setAttribute("aria-selected", active ? "true" : "false");
    if (panel) panel.hidden = !active;
  }
  if (name === "chat") {
    const chatBox = $("chat");
    if (chatBox) chatBox.scrollTop = chatBox.scrollHeight;
  }
  if (name === "settings") loadSettings().catch((error) => notice(error.message));
}

/** Rebuild a part only if its data changed, so that text being written, focus and scrolling survive. */
function update(id, data, build, { stickBottom = false } = {}) {
  const key = JSON.stringify(data);
  if (shown.get(id) === key) return;
  const target = $(id);
  if (!target) return;
  if (target.contains(document.activeElement) && document.activeElement.matches("textarea") && document.activeElement.value) return;
  const wasNearBottom = stickBottom && (target.scrollHeight - target.scrollTop - target.clientHeight < 48 || !shown.has(id));
  const scroll = target.scrollTop;
  const focused = target.contains(document.activeElement) ? { ...document.activeElement.dataset } : null;
  const savedSelects = [...target.querySelectorAll("select")].map((s) => [s.name, s.value]);
  const openDetails = new Set([...target.querySelectorAll("details[open][data-keep-open]")].map((d) => d.dataset.keepOpen));
  shown.set(id, key);
  target.replaceChildren(...[build()].flat().filter(Boolean));
  for (const [name, value] of savedSelects) {
    const sel = target.querySelector(`select[name="${name}"]`);
    if (sel && [...sel.options].some((o) => o.value === value)) sel.value = value;
  }
  for (const name of openDetails) {
    const det = target.querySelector(`details[data-keep-open="${name}"]`);
    if (det) det.open = true;
  }
  target.scrollTop = wasNearBottom ? target.scrollHeight : scroll;
  if (focused) {
    const same = [...target.querySelectorAll("button")].find((b) => JSON.stringify(b.dataset) === JSON.stringify(focused));
    same?.focus();
  }
}

function render() {
  const { office, jobs, tasks, workers, providers, speed, messages, events, decisions, coffee } = state;
  update("office", [office, tasks, workers], () => view.officeText(state));
  update("controls", office.state, () => view.controls(state));
  update("needs", needsYou(state), () => view.needs(state));
  update("job-filter", [jobs.map((j) => [j.id, j.project]), filter.job], () => view.jobFilterBar(state, filter.job));
  update("jobs", [jobs, tasks, filter.job], () => view.jobs(state, filter.job));

  const pipe = pipeline(tasks, filter.job);
  const busyCount = workers.filter((w) => w.task_id).length;
  update("worker-summary", [busyCount, workers.length, pipe], () => {
    const parts = [`${busyCount} of ${workers.length} busy`];
    if (pipe.reviewing) parts.push(`${pipe.reviewing} in review`);
    if (pipe.awaitingReview) parts.push(`${pipe.awaitingReview} awaiting review`);
    if (pipe.ready) parts.push(`${pipe.ready} ready`);
    if (pipe.waiting) parts.push(`${pipe.waiting} waiting`);
    return parts.join(" · ");
  });

  update("workers", workers, () => view.workers(state));
  update("staff", [workers, tasks.map((t) => [t.id, t.title])], () => view.staffTable(state));
  update("providers", providers, () => view.providers(state));

  update("graph", [
    jobs.map((j) => [j.id, j.project, j.state]),
    tasks.map((t) => [t.id, t.job_id, t.parent_id, t.kind, t.title, t.state, t.agent_id, t.depends_on]),
    filter.job,
  ], () => graph.dependencyGraph(state, filter.job));

  update("tasks", [tasks, workers.map((w) => [w.task_id, w.since]), filter], () => view.tasks(state, filter));
  update("decisions", [decisions ?? [], filter.job], () => view.decisions(state, filter.job));

  update("coffee-control", [office.state, coffee?.active ?? false], () => view.coffeeControl(state));
  update("coffee-banner", coffee ?? null, () => view.coffeeBanner(state));
  update("chat", [
    messages, coffee?.messages ?? [], tasks.map((t) => [t.id, t.title]), workers.map((w) => [w.id, w.role]),
    filter.job, filter.chatMode,
  ], () => view.chat(state, { job: filter.job, mode: filter.chatMode }), { stickBottom: true });
  update("chat-compose", [
    tasks.filter((t) => !filter.job || t.job_id === filter.job).map((t) => [t.id, t.state, t.title]),
    workers.map((w) => w.id), filter.job,
  ], () => view.chatComposer(state, filter.job));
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

  // Tab counters
  const openTaskCount = tasks.filter((t) => (!filter.job || t.job_id === filter.job) && !internal(t) && !ended(t.state)).length;
  const chatCount = messages.filter((m) => !filter.job || m.job_id === filter.job).length + (coffee?.messages?.length ?? 0);
  if ($("count-tasks")) $("count-tasks").textContent = openTaskCount ? String(openTaskCount) : "";
  if ($("count-chat")) $("count-chat").textContent = coffee?.active ? "break" : (chatCount ? String(chatCount) : "");

  for (const chip of document.querySelectorAll("[data-chat-mode]")) {
    chip.setAttribute("aria-pressed", chip.dataset.chatMode === filter.chatMode ? "true" : "false");
  }

  const waiting = needsYou(state);
  const count = waiting.tasks.length + waiting.questions.length;
  document.title = count ? `(${count}) AI-Council` : "AI-Council";
  tick();
}

function tick() {
  const at = Date.now() / 1000 + offset;
  for (const node of document.querySelectorAll("[data-since]")) node.textContent = duration(at - Number(node.dataset.since));
  for (const node of document.querySelectorAll("[data-until]")) {
    node.textContent = `${duration(Math.max(0, Number(node.dataset.until) - at))} left`;
  }
}

function renderSettings() {
  const target = $("settings");
  if (target) target.replaceChildren(...[view.settingsPanel(settingsData)].flat().filter(Boolean));
}

async function loadSettings() {
  const reply = await ask("api/settings", { cache: "no-store" });
  const body = await reply.json();
  if (!reply.ok) throw new Error(body.error);
  settingsData = body;
  renderSettings();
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
  update("detail", [found, state?.tasks ?? null], () => view.detail(found, state?.tasks ?? null));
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

async function click(target) {
  const { action, id, open: task, job, write, to, reply, close, chatMode, chatSend, tab, saveSettings } = target.dataset;
  if (tab) {
    setTab(tab);
  } else if (action) {
    if (!CONFIRM[action] || confirm(CONFIRM[action])) await post("api/action", { action, id: id ?? "" });
  } else if (task) {
    await showTask(task);
  } else if (job !== undefined) {
    filter.job = job || null;
    if (state) render();
  } else if (chatMode) {
    filter.chatMode = chatMode;
    shown.delete("chat");
    if (state) render();
  } else if (chatSend !== undefined) {
    const box = target.closest(".chat-form");
    const text = box.querySelector("textarea");
    const taskId = box.querySelector('select[name="task"]')?.value;
    const recipient = box.querySelector('select[name="to"]')?.value;
    if (!text.value.trim()) return text.focus();
    const body = text.value;
    text.value = "";
    if (!(await post("api/message", { task: taskId, to: recipient, body, reply_to: "" }))) text.value = body;
  } else if (write) {
    const text = target.closest(".compose").querySelector("textarea");
    if (!text.value.trim()) return text.focus();
    const body = text.value;
    text.value = "";
    if (!(await post("api/message", { task: write, to, body, reply_to: reply ?? "" }))) text.value = body;
  } else if (saveSettings !== undefined) {
    const form = target.closest(".settings-form");
    if (!form) return;
    const payload = view.readSettingsForm(form, settingsData);
    const reply = await ask("api/settings", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(payload),
    });
    const said = await reply.json();
    if (!reply.ok) return notice(said.error);
    notice(said.message);
    settingsData = said.settings;
    renderSettings();
    tag = "";
    await load();
  } else if (close !== undefined) {
    $("detail").close();
  }
}

document.addEventListener("click", (event) => {
  const trigger = event.target.closest("button, [data-open]");
  if (trigger) click(trigger).catch((error) => notice(error.message));
  else if (event.target === $("detail")) $("detail").close();
});
document.addEventListener("keydown", (event) => {
  if ((event.ctrlKey || event.metaKey) && event.key === "Enter" && event.target.matches?.(".chat-form textarea")) {
    const send = event.target.closest(".chat-form")?.querySelector("[data-chat-send]");
    if (send) click(send).catch((error) => notice(error.message));
  } else if ((event.key === "Enter" || event.key === " ") && event.target.matches?.(".dag-node")) {
    event.preventDefault();
    click(event.target).catch((error) => notice(error.message));
  }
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
$("graph").addEventListener("pointerover", (event) => {
  const node = event.target.closest?.(".dag-node");
  if (node) graph.highlight($("graph"), node.getAttribute("data-node"));
});
$("graph").addEventListener("pointerleave", () => graph.highlight($("graph"), null));

addEventListener("hashchange", () => location.reload()); // another key in the same tab
setTab(filter.tab);
setInterval(tick, 1000);
poll();
