// Turns the state of the office into elements. Every function only builds and returns elements (or null for nothing).
// Clicks are handled in app.js, which looks at these attributes of a button:
//   data-action="retry" data-id="t-1"   an action of the office: pause, resume, stop, approve, reject, retry, cancel
//   data-open="t-1"                     show the task in the side panel
//   data-job="j-1"                      show only this job; "" shows all
//   data-write="t-1"                    send the text of the textarea in the same .compose element about this task,
//                                       with data-to="<agent>" and, for an answer, data-reply="<message id>"
// A time that must keep running is <span data-since="<unix seconds>">; app.js fills in the text, such as "3 min".

import { el, linkable } from "./el.js";
import {
  activeReview, avatar, chatMessages, clock, compact, duration, ended, internal, label, needsYou, parts, pipeline,
  plural, role, taskStatus, tone, visible,
} from "./logic.js";

const firstLine = (text) => text.split(/\r?\n/)[0];

function timeSpan(since, now) {
  return el("span", { "data-since": since }, typeof now === "number" ? duration(now - since) : null);
}

function actionsFor(task) {
  if (task.state === "NEEDS_HELP") {
    return [
      el("button", { class: "main", "data-action": "retry", "data-id": task.id }, "Try again"),
      el("button", { "data-action": "cancel", "data-id": task.id }, "Give up"),
    ];
  }
  if (task.state === "NEEDS_APPROVAL") {
    return [
      el("button", { class: "main", "data-action": "approve", "data-id": task.id }, "Approve"),
      el("button", { "data-action": "reject", "data-id": task.id }, "Reject"),
    ];
  }
  if (!ended(task.state)) {
    return [el("button", { class: "danger", "data-action": "cancel", "data-id": task.id }, "Cancel task")];
  }
  return [];
}

function messageItem(message, findTask) {
  const task = findTask(message.task_id);
  const unread = !message.read && message.recipient !== "human" ? ", unread" : "";
  return el("li", null,
    el("div", { class: "quiet" },
      clock(message.at), ` ${message.sender} to ${message.recipient}, `, role(message.type), unread),
    task ? el("button", { class: "link", "data-open": task.id }, task.title) : null,
    el("div", { class: "body" }, message.body),
  );
}

function taskMark(task, tasks) {
  const status = taskStatus(task, tasks);
  return el("span", { class: `state ${status.tone}` }, status.text);
}

function taskRow(state, task) {
  const review = activeReview(task, state.tasks);
  const activeTaskId = review ? review.id : task.id;
  const worker = state.workers.find((w) => w.task_id === activeTaskId);
  const since = (task.state === "RUNNING" || review) ? (worker?.since ?? null) : null;
  const status = taskStatus(task, state.tasks);
  const showWhy = task.reason && (status.tone === "bad" || status.tone === "wait" || task.state === "READY");
  const waitingOn = task.state === "WAITING_DEPENDENCY" && task.depends_on?.length
    ? `waits on ${task.depends_on.length}`
    : null;
  const who = review ? review.agent_id : (task.state === "REVIEWING" ? null : task.agent_id);
  return el("button", { class: "task", "data-open": task.id, vars: { "--depth": task.depth } },
    taskMark(task, state.tasks),
    el("span", { class: "title" }, task.title),
    who || since != null || waitingOn
      ? el("span", { class: "quiet" },
        who,
        since != null ? [" ", timeSpan(since, state.now)] : null,
        !who && waitingOn ? waitingOn : null)
      : null,
    showWhy ? el("div", { class: "quiet why" }, firstLine(task.reason)) : null,
  );
}

/** <span class="state TONE">LABEL</span>, from `tone` and `label`. */
export function stateMark(state) {
  return el("span", { class: `state ${tone(state)}` }, label(state));
}

/** The sentence in the header, as plain text: "Open", "Paused: running turns end, no new ones start",
 *  "Stopped: nothing runs until you resume" or "Closed: start it with `ai-council serve`". While open it goes on with
 *  ", 3 workers busy, 12 tasks to go" (tasks that are not internal and have not ended; "1 worker busy", "1 task to
 *  go"), and then, if there is pressure, ". This computer is busy: <pressure>". */
export function officeText(state) {
  const office = state.office;
  const base = {
    open: "Open",
    paused: "Paused: running turns end, no new ones start",
    stopped: "Stopped: nothing runs until you resume",
    closed: "Closed: start it with `ai-council serve`",
  }[office.state] ?? office.state;
  if (office.state !== "open") return base;
  const busy = state.workers.filter((w) => w.task_id).length;
  const left = state.tasks.filter((task) => !internal(task) && !ended(task.state)).length;
  let text = `${base}, ${plural(busy, "worker")} busy, ${plural(left, "task")} to go`;
  if (office.pressure) text += `. This computer is busy: ${office.pressure}`;
  return text;
}

/** The buttons in the header, as an array: "Pause" (pause) and "Stop everything" (stop, class "danger") while open or
 *  closed, "Resume" (resume, class "main") while paused or stopped; while paused also "Stop everything". */
export function controls(state) {
  const name = state.office.state;
  if (name === "open" || name === "closed") {
    return [
      el("button", { "data-action": "pause" }, "Pause"),
      el("button", { class: "danger", "data-action": "stop" }, "Stop everything"),
    ];
  }
  if (name === "paused") {
    return [
      el("button", { class: "main", "data-action": "resume" }, "Resume"),
      el("button", { class: "danger", "data-action": "stop" }, "Stop everything"),
    ];
  }
  if (name === "stopped") {
    return [el("button", { class: "main", "data-action": "resume" }, "Resume")];
  }
  return [];
}

/** A link to a pull request on GitHub with its title as text, which opens in a new tab: an <a> of class "link" with href,
 *  target "_blank" and rel "noreferrer". Only an address that starts with "https://github.com/" becomes a link;
 *  otherwise a <span> with the title. */
export function pullLink(pull) {
  if (linkable(pull.url)) {
    return el("a", { class: "link", href: pull.url, target: "_blank", rel: "noreferrer" }, pull.title);
  }
  return el("span", null, pull.title);
}

/** What needs a person, or null if nothing does: an array of <h2>Needs you</h2> and a <ul> with one <li> each.
 *  First the questions to the person: a line "<sender> asks:" (class "quiet") with the task's title as a data-open
 *  button of class "link", the body (class "reason"), and a .compose <div> with a <textarea> (aria-label "Answer to
 *  <sender>") and an "Answer" button (class "main", data-write, data-to, data-reply).
 *  Then the tasks: stateMark, the title as a data-open button (class "link"), the reason (class "reason") and .actions
 *  with "Approve" (class "main") and "Reject" for NEEDS_APPROVAL, or "Try again" (retry, class "main") and "Give up"
 *  (cancel) for NEEDS_HELP.
 *  Then the pull requests: a <div> of class "quiet" with "Pull request", then `pullLink`, then the note (class
 *  "reason") if there is one. */
export function needs(state) {
  const { tasks, questions, pulls } = needsYou(state);
  if (!tasks.length && !questions.length && !pulls.length) return null;
  const items = [];
  for (const message of questions) {
    const task = state.tasks.find((t) => t.id === message.task_id);
    items.push(el("li", null,
      el("div", { class: "quiet" },
        `${message.sender} asks:`,
        task ? [" ", el("button", { class: "link", "data-open": task.id }, task.title)] : null),
      el("div", { class: "reason" }, message.body),
      el("div", { class: "compose" },
        el("textarea", { "aria-label": `Answer to ${message.sender}` }),
        el("button", {
          class: "main",
          "data-write": message.task_id,
          "data-to": message.sender,
          "data-reply": message.id,
        }, "Answer"),
      ),
    ));
  }
  for (const task of tasks) {
    items.push(el("li", null,
      stateMark(task.state),
      el("button", { class: "link", "data-open": task.id }, task.title),
      el("div", { class: "reason" }, task.reason),
      el("div", { class: "actions" }, actionsFor(task)),
    ));
  }
  for (const pull of pulls) {
    items.push(el("li", null,
      el("div", { class: "quiet" }, "Pull request"),
      pullLink(pull),
      pull.note ? el("div", { class: "reason" }, pull.note) : null,
    ));
  }
  return [el("h2", null, "Needs you"), el("ul", null, items)];
}

/** One <li> per job in a <ul>, or null without jobs. Each holds a button of class "job" with data-job and aria-pressed
 *  "true" or "false"; the button of the selected job has data-job="" so that a second click shows all jobs again.
 *  Inside: the project (class "quiet"), the objective in <strong>, a .bar with an <i> for each of done (class "good"),
 *  busy ("busy") and bad ("bad") that is not 0, whose flex-grow is that number, and one <i> without class for the
 *  open ones; then a line of class "quiet" such as "12 of 20 done, 3 in progress, 1 needs a look". Leave out parts
 *  that are 0, but never "x of y done". Finished and cancelled jobs say "Finished" or "Cancelled" before it, separated
 *  by ": ". Use `parts`. A job with a pull request that was opened or is not over has one more line of class "quiet"
 *  below: "Pull request 12 waits for Copilot" (number and `doing`), or without the number if there is none yet. Its
 *  class is "quiet bad" if it needs a person. */
export function jobs(state, selected) {
  if (!state.jobs.length) return null;
  return el("ul", null, state.jobs.map((job) => {
    const progress = parts(job, state.tasks);
    const on = job.id === selected;
    const counts = [`${progress.done} of ${progress.total} done`];
    if (progress.busy) counts.push(`${progress.busy} in progress`);
    if (progress.bad) counts.push(`${progress.bad} ${progress.bad === 1 ? "needs" : "need"} a look`);
    const before = job.state === "FINISHED" ? "Finished: " : job.state === "CANCELLED" ? "Cancelled: " : "";
    const pull = (state.pulls ?? []).find((p) => p.job_id === job.id);
    const pullLine = pull && (pull.number != null || !pull.over)
      ? el("div", { class: pull.needs_person ? "quiet bad" : "quiet" },
        `Pull request${pull.number != null ? ` ${pull.number}` : ""} ${pull.doing}`)
      : null;
    return el("li", null,
      el("button", {
        class: "job",
        "data-job": on ? "" : job.id,
        "aria-pressed": on ? "true" : "false",
      },
        el("div", { class: "quiet job-meta" },
          el("span", null, job.project),
          job.mode ? el("span", { class: "badge" }, job.mode) : null,
          job.state === "ACTIVE" ? timeSpan(job.created_at, state.now) : null),
        el("strong", null, job.objective),
        el("div", { class: "bar" },
          progress.done ? el("i", { class: "good", vars: { "flex-grow": progress.done } }) : null,
          progress.busy ? el("i", { class: "busy", vars: { "flex-grow": progress.busy } }) : null,
          progress.bad ? el("i", { class: "bad", vars: { "flex-grow": progress.bad } }) : null,
          progress.open ? el("i", { vars: { "flex-grow": progress.open } }) : null,
        ),
        el("div", { class: "quiet" }, `${before}${counts.join(", ")}`),
        pullLine,
      ),
    );
  }));
}

/** The task list for the chosen filter ({job, showEnded, showInternal}, see `visible`). If tasks of more than one job
 *  are shown, each job's tasks follow an <h3 class="group"> with the job's objective. Each task is a button of class
 *  "task" with data-open and the CSS variable --depth: stateMark; the title (class "title"); then (class "quiet") the
 *  agent if there is one, followed for RUNNING tasks by the data-since span of its worker's `since`; and, only if the
 *  task has a reason and is in the tone "bad" or "wait" or is READY, the first line of the reason (class "quiet why").
 *  Without tasks to show, a paragraph of class "empty": "No tasks yet. Start one with `ai-council run`." if there are
 *  no tasks at all, otherwise "Nothing open here." */
export function tasks(state, filter) {
  const shown = visible(state.tasks, filter);
  if (!shown.length) {
    const text = state.tasks.length ? "Nothing open here." : "No tasks yet. Start one with `ai-council run`.";
    return el("p", { class: "empty" }, text);
  }
  const jobIds = [...new Set(shown.map((task) => task.job_id))];
  if (jobIds.length === 1) return shown.map((task) => taskRow(state, task));
  const out = [];
  for (const jobId of jobIds) {
    const job = state.jobs.find((j) => j.id === jobId);
    out.push(el("h3", { class: "group" }, job ? job.objective : jobId));
    for (const task of shown) if (task.job_id === jobId) out.push(taskRow(state, task));
  }
  return out;
}

const WORKER_GROUPS = [
  ["Architects & Reviewers", new Set(["chief_architect", "senior_reviewer", "research_consultant"])],
  ["Senior Engineers", new Set(["senior_engineer"])],
  ["Juniors", null],
];

function workerGroup(roleName) {
  for (const [title, roles] of WORKER_GROUPS) {
    if (roles === null || roles.has(roleName)) return title;
  }
  return "Juniors";
}

function deskCard(state, w) {
  const isBusy = Boolean(w.task_id);
  const task = w.task_id ? state.tasks.find((t) => t.id === w.task_id) : null;
  const meta = [w.provider, w.model].filter(Boolean).join(" · ");
  const turns = w.turns ? ` · ${plural(w.turns, "turn")} (24h)` : "";
  return el("article", { class: isBusy ? "desk busy" : w.on_break ? "desk coffee" : "desk" },
    el("div", { class: "name" },
      el("strong", null, w.id),
      isBusy && w.since != null ? timeSpan(w.since, state.now) : null,
    ),
    el("div", { class: "quiet" }, role(w.role) + (w.extra ? ", extra" : "")),
    meta ? el("div", { class: "quiet desk-model" }, `${meta}${turns}`) : null,
    isBusy
      ? [
        task ? el("button", { class: "link", "data-open": task.id }, task.title) : null,
        el("div", { class: "quiet" }, `${plural(w.requests, "request")}, ${compact(w.tokens)} tokens`),
      ]
      : [
        el("div", { class: "quiet" }, "Free"),
        w.on_break ? el("div", { class: "quiet coffee-tag" }, "On coffee break") : null,
        w.unread ? el("div", { class: "quiet" }, plural(w.unread, "unread message")) : null,
      ],
  );
}

/** The desks grouped by tier (Architects & Reviewers, Senior Engineers, Juniors), with busy workers first in each
 *  group. When only one group is present, renders a single <div class="desks"> without extra headings. */
export function workers(state) {
  const busy = (w) => Boolean(w.task_id);
  const orderGroup = (list) => [...list.filter(busy), ...list.filter((w) => !busy(w))];
  const buckets = new Map(WORKER_GROUPS.map(([title]) => [title, []]));
  for (const w of state.workers) buckets.get(workerGroup(w.role)).push(w);
  const present = [...buckets.entries()].filter(([, list]) => list.length > 0);
  if (present.length <= 1) {
    return el("div", { class: "desks" }, orderGroup(state.workers).map((w) => deskCard(state, w)));
  }
  return el("div", { class: "desk-groups" }, present.map(([title, list]) => {
    const ordered = orderGroup(list);
    const active = ordered.filter(busy).length;
    return el("div", { class: "desk-group" },
      el("div", { class: "desk-group-head" },
        el("h3", null, title),
        el("span", { class: "quiet" }, `${active} / ${ordered.length} busy`),
      ),
      el("div", { class: "desks" }, ordered.map((w) => deskCard(state, w))),
    );
  }));
}

/** A table in a <div class="table"> with a row per provider and the columns Provider, State, At the same time,
 *  Speed now, Normal speed, Last 24 hours, Subscription. State: a span of class "state" and a tone (available: good,
 *  waiting: wait, paused: off) with the word and, while waiting, "again in 5 min" or "again in about 5 min" if the reset time is not
 *  known; below it the detail (class "quiet") if there is one. At the same time: "6 of 12, 3 waiting" (without the
 *  second part if none waits), or "–" if `limit` is null. Speeds: "85 tokens/s", rounded, or "–". Last 24 hours:
 *  "1,204 requests, 4.2M tokens". Subscription: a line per entry of `left`, or "–". In the last cell a button "Pause"
 *  or "Resume" with the provider's name as data-id. */
export function providers(state) {
  const tones = { available: "good", waiting: "wait", paused: "off" };
  const speed = (value) => (value == null ? "–" : `${Math.round(value)} tokens/s`);
  const rows = state.providers.map((p) => {
    const waiting = p.state === "waiting" && p.next_try != null;
    const word = waiting
      ? `${p.state}, again in ${p.reset_known ? "" : "about "}${duration(p.next_try - state.now)}`
      : p.state;
    const same = p.limit == null
      ? "–"
      : `${p.in_flight} of ${p.limit}${p.waiting ? `, ${p.waiting} waiting` : ""}`;
    const action = p.state === "paused" ? ["resume", "Resume"] : ["pause", "Pause"];
    const caps = [
      p.max_usage != null ? `cap ${Math.round(p.max_usage * 100)}%` : null,
      p.max_per_day != null ? `${p.max_per_day} turns/24h` : null,
    ].filter(Boolean);
    const subLines = [
      ...(p.left ?? []).map((line) => el("div", null, line)),
      caps.length ? el("div", { class: "quiet" }, caps.join(" · ")) : null,
    ].filter(Boolean);
    return el("tr", null,
      el("td", null, p.name),
      el("td", null,
        el("span", { class: `state ${tones[p.state] ?? "off"}` }, word),
        p.detail ? el("div", { class: "quiet" }, p.detail) : null,
      ),
      el("td", null, same),
      el("td", null, speed(p.speed)),
      el("td", null, speed(p.normal_speed)),
      el("td", null, `${plural(p.requests_24h, "request")}, ${compact(p.tokens_24h)} tokens`),
      el("td", null, subLines.length ? subLines : "–"),
      el("td", null, el("button", { "data-action": action[0], "data-id": p.name }, action[1])),
    );
  });
  const head = ["Provider", "State", "At the same time", "Speed now", "Normal speed", "Last 24 hours", "Subscription", ""];
  return el("div", { class: "table" },
    el("table", null,
      el("thead", null, el("tr", null, head.map((name) => el("th", null, name)))),
      el("tbody", null, rows),
    ),
  );
}

/** A <ul class="feed"> of the messages of the chosen job (or all), newest first as given: a line of class "quiet" with
 *  the clock time, "<sender> to <recipient>", the type through `role`, and ", unread" if it was not read and is not to
 *  "human"; the task's title as data-open button of class "link", if the task is known; the body (class "body").
 *  "No messages yet." (class "empty") without any. */
export function messages(state, job) {
  const shown = state.messages.filter((message) => !job || message.job_id === job);
  if (!shown.length) return el("p", { class: "empty" }, "No messages yet.");
  const findTask = (id) => state.tasks.find((task) => task.id === id);
  return el("ul", { class: "feed" }, shown.map((message) => messageItem(message, findTask)));
}

/** Overview KPI cards: active workers, live task pipeline breakdown, 24h throughput, and chat/decisions counts. */
export function summary(state, job = null) {
  if (!state.jobs.length && !state.tasks.length && !state.messages.length) return null;
  const busyWorkers = state.workers.filter((w) => w.task_id);
  const extras = busyWorkers.filter((w) => w.extra).length;
  const pipe = pipeline(state.tasks, job);
  const totalReq = state.providers.reduce((sum, p) => sum + (p.requests_24h || 0), 0);
  const totalTok = state.providers.reduce((sum, p) => sum + (p.tokens_24h || 0), 0);
  const speeds = state.providers.map((p) => p.speed).filter((s) => typeof s === "number");
  const liveSpeed = speeds.length ? `${Math.round(Math.max(...speeds))} tok/s` : "idle";
  const allChat = chatMessages(state.messages, { job, mode: "all" });
  const botChat = chatMessages(state.messages, { job, mode: "bots" });
  const decisionsCount = (state.decisions ?? []).filter((d) => !job || d.job_id === job).length;

  const pills = [
    ["working", "Working", "busy"],
    ["checking", "Checking", "busy"],
    ["reviewing", "In review", "busy"],
    ["awaitingReview", "Awaiting review", "wait"],
    ["ready", "Ready", "off"],
    ["waiting", "Waiting", "wait"],
    ["done", "Done", "good"],
    ["stuck", "Stuck", "bad"],
  ].filter(([key]) => pipe[key] > 0)
    .map(([key, name, t]) => el("span", { class: `pill ${t}` }, `${pipe[key]} ${name}`));

  return el("div", { class: "kpis" },
    el("div", { class: "kpi" },
      el("div", { class: "quiet" }, "Active workers"),
      el("strong", null, `${busyWorkers.length} / ${state.workers.length}`),
      el("div", { class: "quiet" }, extras ? `includes ${plural(extras, "extra worker")}` : "configured staff"),
    ),
    el("div", { class: "kpi kpi-wide" },
      el("div", { class: "quiet" }, `Task pipeline (${pipe.total} total)`),
      el("div", { class: "pills" }, pills.length ? pills : el("span", { class: "quiet" }, "No active tasks")),
    ),
    el("div", { class: "kpi" },
      el("div", { class: "quiet" }, "Models (24h)"),
      el("strong", null, `${compact(totalTok)} tokens`),
      el("div", { class: "quiet" }, `${plural(totalReq, "request")} · ${liveSpeed}`),
    ),
    el("div", { class: "kpi" },
      el("div", { class: "quiet" }, "Communication"),
      el("strong", null, plural(allChat.length, "message")),
      el("div", { class: "quiet" }, `${plural(botChat.length, "bot-to-bot")} · ${plural(decisionsCount, "decision")}`),
    ),
  );
}

/** Button to start or end a 5-minute coffee break among idle non-supervisor agents. */
export function coffeeControl(state) {
  if (state.office.state === "stopped") return null;
  if (state.coffee?.active) {
    return el("button", { type: "button", class: "coffee-btn active", "data-action": "end_coffee_break" }, "End break");
  }
  return el("button", { type: "button", class: "coffee-btn", "data-action": "coffee_break" }, "Coffee break");
}

/** Live banner above the chat when agents are on a coffee break, or null otherwise. */
export function coffeeBanner(state) {
  const c = state.coffee;
  if (!c?.active) return null;
  const who = (c.participants ?? []).join(", ");
  const left = c.until != null ? `${duration(Math.max(0, c.until - state.now))} left` : null;
  return el("div", { class: "coffee-bar" },
    el("strong", null, "Coffee break"),
    who ? el("span", { class: "quiet" }, who) : null,
    c.until != null ? el("span", { class: "quiet coffee-left", "data-until": c.until }, left) : null,
  );
}

/** Group-chat style conversation window showing bots talking directly to each other (and to the person), oldest first
 *  so newest messages appear at the bottom like a chat room. */
export function chat(state, { job = null, mode = "all" } = {}) {
  const shown = chatMessages(state.messages, { job, mode, coffee: state.coffee });
  if (!shown.length) {
    const empty = mode === "coffee"
      ? "No coffee break chatter yet. Start a coffee break to let idle bots chat."
      : mode === "bots"
        ? "No bot-to-bot messages yet."
        : mode === "open"
          ? "No open or unread messages."
          : "No messages yet.";
    return el("p", { class: "empty" }, empty);
  }
  const byId = new Map(state.messages.map((m) => [m.id, m]));
  const findTask = (id) => (id ? state.tasks.find((t) => t.id === id) : null);
  const roleOf = (id) => {
    const worker = state.workers.find((w) => w.id === id || id.startsWith(`${w.id}-`));
    return worker ? role(worker.role) : null;
  };
  const typeTone = {
    blocker: "bad",
    answer: "good",
    review_request: "busy",
    question: "wait",
    decision: "good",
    coffee_break: "coffee",
  };

  return el("ol", { class: "chat-log" }, shown.map((m) => {
    const av = avatar(m.sender);
    const mine = m.sender === "human";
    const system = m.sender === "orchestrator";
    const parent = m.reply_to ? byId.get(m.reply_to) : null;
    const task = findTask(m.task_id);
    const senderRole = roleOf(m.sender);
    const unread = !m.read && m.recipient !== "human";
    const refs = (m.refs ?? []).slice(0, 6);
    const extraRefs = Math.max(0, (m.refs ?? []).length - refs.length);
    const cls = mine ? "chat-msg mine" : m.coffee ? "chat-msg coffee" : system ? "chat-msg system" : "chat-msg";
    return el("li", { class: cls, "data-msg": m.id },
      !mine ? el("span", { class: `avatar av-${av.slot}`, title: m.sender, "aria-hidden": "true" }, av.initials) : null,
      el("div", { class: "chat-bubble" },
        el("div", { class: "chat-head" },
          el("strong", { class: "chat-sender" }, m.sender),
          senderRole ? el("span", { class: "quiet" }, senderRole) : null,
          el("span", { class: "chat-arrow", "aria-hidden": "true" }, "→"),
          el("span", { class: "chat-recipient" }, m.recipient),
          el("span", { class: `tag ${typeTone[m.type] ?? "off"}` }, m.coffee ? "coffee break" : role(m.type)),
          unread ? el("span", { class: "chat-unread", title: "Unread" }, "unread") : null,
          el("span", { class: "quiet chat-time" }, clock(m.at)),
        ),
        parent
          ? el("blockquote", { class: "chat-quote" },
            el("strong", null, `↩ ${parent.sender}: `),
            firstLine(parent.body).slice(0, 140),
          )
          : null,
        el("div", { class: "chat-body" }, m.body),
        task || m.evidence === "observed" || refs.length
          ? el("div", { class: "chat-foot" },
            task ? el("button", { class: "link chat-task", "data-open": task.id }, task.title) : null,
            m.evidence === "observed" ? el("span", { class: "badge" }, "observed") : null,
            refs.map((ref) => el("code", { class: "ref" }, ref)),
            extraRefs ? el("span", { class: "quiet" }, `+${extraRefs} more`) : null,
          )
          : null,
      ),
    );
  }));
}

/** Quick message composer at the bottom of the Office Chat for chiming into an active task. */
export function chatComposer(state, job = null) {
  const openTasks = state.tasks.filter(
    (t) => (!job || t.job_id === job) && !ended(t.state) && !internal(t),
  );
  if (!openTasks.length || !state.workers.length) return null;
  const recipients = state.workers.map((w) => w.id);
  return el("div", { class: "compose chat-form" },
    el("div", { class: "chat-targets" },
      el("select", { name: "task", "aria-label": "Task" },
        openTasks.map((t) => el("option", { value: t.id }, firstLine(t.title).slice(0, 70))),
      ),
      el("select", { name: "to", "aria-label": "Recipient" },
        recipients.map((id) => el("option", { value: id }, id)),
      ),
    ),
    el("div", { class: "chat-input-row" },
      el("textarea", { "aria-label": "Message to the office", placeholder: "Send a note or guidance to a bot…" }),
      el("button", { class: "main", "data-chat-send": true }, "Send"),
    ),
  );
}

/** Shared architectural decisions recorded by agents for the chosen job (or all). */
export function decisions(state, job = null) {
  const shown = (state.decisions ?? []).filter((d) => !job || d.job_id === job);
  if (!shown.length) return el("p", { class: "empty" }, "No decisions recorded yet.");
  const findTask = (id) => (id ? state.tasks.find((t) => t.id === id) : null);
  return el("ul", { class: "decision-list" }, shown.map((d) => {
    const task = findTask(d.task_id);
    return el("li", { class: "decision-item" },
      el("div", { class: "decision-head" },
        el("strong", null, d.title),
        el("span", { class: "quiet" }, `${d.author} · ${clock(d.at)}`),
        task ? el("button", { class: "link", "data-open": task.id }, task.title) : null,
      ),
      el("div", { class: "body" }, d.body),
    );
  }));
}

/** Detailed staff roster table for the Chat & Staff tab. */
export function staffTable(state) {
  if (!state.workers.length) return el("p", { class: "empty" }, "No workers configured.");
  const busy = (w) => Boolean(w.task_id);
  const ordered = [...state.workers.filter(busy), ...state.workers.filter((w) => !busy(w))];
  const head = ["Agent", "Role", "Model", "Status", "Current task", "24h turns", "Unread"];
  const rows = ordered.map((w) => {
    const task = w.task_id ? state.tasks.find((t) => t.id === w.task_id) : null;
    const status = busy(w)
      ? el("span", { class: "state busy" }, "Working")
      : w.on_break
        ? el("span", { class: "state wait" }, "Coffee break")
        : el("span", { class: "state off" }, "Free");
    const taskCell = busy(w) && task
      ? [
        el("button", { class: "link", "data-open": task.id }, task.title),
        w.since != null ? el("div", { class: "quiet" }, [timeSpan(w.since, state.now), ` · ${plural(w.requests, "req")} · ${compact(w.tokens)} tok`]) : null,
      ]
      : "–";
    return el("tr", null,
      el("td", null, el("strong", null, w.id), w.extra ? el("span", { class: "quiet" }, " (extra)") : null),
      el("td", null, role(w.role)),
      el("td", { class: "mono" }, `${w.provider} / ${w.model}`),
      el("td", null, status),
      el("td", null, taskCell),
      el("td", { class: "number" }, compact(w.turns)),
      el("td", { class: "number" }, w.unread ? compact(w.unread) : "–"),
    );
  });
  const tableEl = el("div", { class: "table" },
    el("table", null,
      el("thead", null, el("tr", null, head.map((name, i) => el("th", { class: i >= 5 ? "number" : null }, name)))),
      el("tbody", null, rows),
    ),
  );
  const withMemory = ordered.filter(
    (w) => w.memory && (w.memory.past_work || w.memory.last_break || w.memory.recent_work?.length),
  );
  if (!withMemory.length) return tableEl;
  const memSection = el("details", { class: "mem-peek", "data-keep-open": "mem-peek" },
    el("summary", null, `Personal break-room memories (${plural(withMemory.length, "agent")} · never shared with work turns)`),
    el("div", { class: "mem-list" }, withMemory.map((w) => el("div", { class: "mem-item" },
      el("div", { class: "mem-head" },
        el("strong", null, w.id),
        el("span", { class: "quiet" }, role(w.role)),
      ),
      w.memory.past_work ? el("div", { class: "mem-block" },
        el("div", { class: "mem-label" }, "Past work"),
        el("div", { class: "mem-body" }, w.memory.past_work),
      ) : null,
      w.memory.recent_work?.length ? el("div", { class: "mem-block" },
        el("div", { class: "mem-label" }, "Since last break"),
        el("ul", { class: "mem-recent" }, w.memory.recent_work.map((line) => el("li", null, line))),
      ) : null,
      w.memory.last_break ? el("div", { class: "mem-block" },
        el("div", { class: "mem-label" }, "Last break"),
        el("div", { class: "mem-body" }, w.memory.last_break),
      ) : null,
    ))),
  );
  return el("div", { class: "staff-wrap" }, tableEl, memSection);
}

/** Concise one-line job filter indicator in the tab bar when a single job is selected. */
export function jobFilterBar(state, selected) {
  if (!selected) return null;
  const job = state.jobs.find((j) => j.id === selected);
  if (!job) return null;
  return [
    el("span", { class: "quiet" }, `Job: ${job.project}`),
    el("button", { type: "button", class: "link", "data-job": "" }, "Show all"),
  ];
}

/** A <ul class="feed"> of the events of the chosen job (or all; events without a job are always shown): the clock time
 *  (class "quiet") and the text, whose element has the level as class if it is "good" or "bad". The text is a
 *  data-open button of class "link" if the event has a task. "Nothing has happened yet." (class "empty") without any. */
export function events(state, job) {
  const shown = state.events.filter((event) => !job || event.job_id == null || event.job_id === job);
  if (!shown.length) return el("p", { class: "empty" }, "Nothing has happened yet.");
  return el("ul", { class: "feed" }, shown.map((event) => {
    const level = event.level === "good" || event.level === "bad" ? event.level : null;
    const content = event.task_id
      ? el("button", { class: level ? `link ${level}` : "link", "data-open": event.task_id }, event.text)
      : el("span", { class: level }, event.text);
    return el("li", null,
      el("span", { class: "quiet" }, clock(event.at)),
      content,
    );
  }));
}

/** The side panel for a TaskDetail (see web/model.py): a <div class="panels"> with
 *  - .top: a <div> with the title in <h2> and below it stateMark, and a button "Close" with data-close
 *  - the reason (class "reason") if there is one, and .actions with the same buttons as in `needs` for its state; tasks
 *    in other states that have not ended get "Cancel task" (cancel, class "danger")
 *  - a <dl>: Id, Kind (with role), Agent, Failed attempts ("2 of 3"), Risk, Data, May change (paths), Checks, Must be true
 *    (acceptance criteria); lists joined by line breaks as separate <div>s; leave out empty ones
 *  - "What to do" with the specification in <pre>, if there is one
 *  - "Attempts": a table with Nr., Agent, Result (outcome, or "running"), Time (duration, or the data-since span),
 *    Requests, Tokens, and the detail (class "quiet") in the Result cell; class "number" for number cells
 *  - "Last check": the state "Passed" or "Failed" and, if it failed, `validation` in <pre>
 *  - "Change": the patch through `diff`, if there is one
 *  - "Answer": the result in <pre>, if there is one
 *  - "Messages": like `messages` but without the title, and for tasks that have not ended a .compose <div> with a <textarea> (aria-label
 *    "Message about this task") and a button "Send" (data-write, data-to: the agent). Only if there is an agent.
 *  Every part with a heading is a <section> with an <h3>. */
export function detail(found, tasks = null) {
  const task = found.task;
  const panels = [];
  panels.push(el("div", { class: "top" },
    el("div", null, el("h2", null, task.title), taskMark(task, tasks)),
    el("button", { "data-close": true }, "Close"),
  ));
  if (task.reason) panels.push(el("div", { class: "reason" }, task.reason));
  const actions = actionsFor(task);
  if (actions.length) panels.push(el("div", { class: "actions" }, actions));

  const facts = [];
  const addFact = (name, value) => {
    facts.push(el("dt", null, name));
    facts.push(el("dd", null, Array.isArray(value) ? value.map((item) => el("div", null, item)) : value));
  };
  addFact("Id", task.id);
  addFact("Kind", `${task.kind} (${role(task.role)})`);
  if (task.agent_id) addFact("Agent", task.agent_id);
  addFact("Failed attempts", `${task.attempts} of ${task.max_attempts}`);
  if (found.risk) addFact("Risk", found.risk);
  if (found.data_policy) addFact("Data", found.data_policy);
  if (found.permitted_paths?.length) addFact("May change", found.permitted_paths);
  if (found.checks?.length) addFact("Checks", found.checks);
  if (found.acceptance_criteria?.length) addFact("Must be true", found.acceptance_criteria);
  if (task.depends_on?.length) {
    facts.push(el("dt", null, "Depends on"));
    facts.push(el("dd", { class: "dep-links" },
      task.depends_on.map((depId) => el("button", { class: "link", "data-open": depId }, depId)),
    ));
  }
  panels.push(el("dl", null, facts));

  if (found.specification) {
    panels.push(el("section", null,
      el("h3", null, "What to do"),
      el("pre", null, found.specification),
    ));
  }

  if (found.attempts.length) {
    const head = [
      ["Nr.", "number"], ["Agent", null], ["Result", null],
      ["Time", null], ["Requests", "number"], ["Tokens", "number"],
    ];
    const rows = found.attempts.map((attempt) => el("tr", null,
      el("td", { class: "number" }, attempt.number),
      el("td", null, attempt.agent_id),
      el("td", null,
        attempt.outcome ?? "running",
        attempt.detail ? el("div", { class: "quiet" }, attempt.detail) : null,
      ),
      el("td", null,
        attempt.ended_at != null
          ? duration(attempt.ended_at - attempt.started_at)
          : timeSpan(attempt.started_at),
      ),
      el("td", { class: "number" }, compact(attempt.requests)),
      el("td", { class: "number" }, compact(attempt.tokens)),
    ));
    panels.push(el("section", null,
      el("h3", null, "Attempts"),
      el("table", null,
        el("thead", null, el("tr", null, head.map(([name, cls]) => el("th", { class: cls }, name)))),
        el("tbody", null, rows),
      ),
    ));
  }

  if (found.validation_passed != null) {
    const check = [el("div", null, found.validation_passed ? "Passed" : "Failed")];
    if (!found.validation_passed && found.validation) check.push(el("pre", null, found.validation));
    panels.push(el("section", null, el("h3", null, "Last check"), check));
  }
  if (found.patch) {
    panels.push(el("section", null, el("h3", null, "Change"), diff(found.patch)));
  }
  if (found.result) {
    panels.push(el("section", null,
      el("h3", null, "Answer"),
      el("pre", null, found.result),
    ));
  }

  const active = !ended(task.state);
  if (found.messages.length || (active && task.agent_id)) {
    const findTask = () => null;
    const content = [
      found.messages.length
        ? el("ul", { class: "feed" }, found.messages.map((message) => messageItem(message, findTask)))
        : el("p", { class: "empty" }, "No messages yet."),
    ];
    if (active && task.agent_id) {
      content.push(el("div", { class: "compose" },
        el("textarea", { "aria-label": "Message about this task" }),
        el("button", { "data-write": task.id, "data-to": task.agent_id }, "Send"),
      ));
    }
    panels.push(el("section", null, el("h3", null, "Messages"), content));
  }
  return el("div", { class: "panels" }, panels);
}

/** <pre class="diff"> with a <span> per line: class "file" for lines that begin with "diff ", "+++ " or "--- ", "add"
 *  for other lines with "+", "del" for other lines with "-", no class for the rest. */
export function diff(patch) {
  return el("pre", { class: "diff" }, patch.split("\n").map((line) => {
    const cls = line.startsWith("diff ") || line.startsWith("+++ ") || line.startsWith("--- ")
      ? "file"
      : line.startsWith("+") ? "add" : line.startsWith("-") ? "del" : null;
    return el("span", { class: cls }, line);
  }));
}

// Settings page. All values come from GET /api/settings; the form is read back by readSettingsForm for POST /api/settings.

const CHECKBOX_VALUE = (node) => {
  if (!node) return false;
  if (typeof node.checked === "boolean") return node.checked;
  const attr = node.getAttribute("checked");
  return attr !== null && attr !== "false";
};

const INPUT_VALUE = (node) => {
  if (!node) return "";
  if (node.tag === "select" || node.tagName === "SELECT") {
    if (typeof node.value === "string" && node.value) return node.value;
    const attr = node.getAttribute("value");
    if (attr !== null) return attr;
    const chosen = [...node.querySelectorAll("option")].find((o) => o.getAttribute("selected") !== null);
    if (chosen) return chosen.getAttribute("value") ?? chosen.textContent;
    return "";
  }
  if (typeof node.value === "string") return node.value;
  return node.getAttribute("value") ?? "";
};

const numberField = (label, name, value, extra = {}) => el("label", { class: "settings-field" },
  el("span", null, label),
  el("input", { type: "number", name, value: value ?? null, ...extra }),
);

const toggleField = (label, name, checked) => el("label", { class: "settings-field settings-check" },
  el("input", { type: "checkbox", name, checked: checked ? true : null }),
  el("span", null, label),
);

/** The settings form for `GET /api/settings` data, or a loading note while it is null. */
export function settingsPanel(cfg) {
  if (!cfg) return el("p", { class: "quiet" }, "Loading settings…");

  const billingLabel = { subscription: "subscription", api: "API-billed", local: "local" };
  const providerRows = (cfg.providers ?? []).map((provider) => {
    const billing = provider.billing ?? provider.kind ?? "";
    const subscription = billing === "subscription";
    const quota = subscription
      ? el("input", {
        type: "number",
        min: 10,
        max: 95,
        step: 5,
        "aria-label": `Quota cap for ${provider.name}`,
        "data-provider-usage": provider.name,
        value: provider.max_usage != null ? Math.round(provider.max_usage * 100) : null,
      })
      : "–";
    return el("tr", null,
      el("td", null, el("strong", null, provider.name)),
      el("td", null,
        billingLabel[billing] ?? billing,
        billing === "api" ? el("div", { class: "quiet" }, "API pay-as-you-go") : null,
      ),
      el("td", null, el("input", {
        type: "checkbox",
        "aria-label": `Enable ${provider.name}`,
        "data-provider-enabled": provider.name,
        checked: provider.enabled ? true : null,
      })),
      el("td", null, quota),
      el("td", null, el("input", {
        type: "number",
        min: 1,
        step: 1,
        placeholder: "unlimited",
        "aria-label": `Max turns per day for ${provider.name}`,
        "data-provider-daily": provider.name,
        value: provider.max_per_day ?? null,
      })),
    );
  });

  const providersSection = el("section", { class: "settings-section" },
    el("h3", null, "Providers (Senior & External Activation)"),
    el("div", { class: "table" },
      el("table", null,
        el("thead", null, el("tr", null,
          ["Provider", "Type", "Enabled", "Quota cap (%)", "Max turns / 24h"].map((name) => el("th", null, name)),
        )),
        el("tbody", null, providerRows),
      ),
    ),
  );

  const modeSection = el("section", { class: "settings-section" },
    el("h3", null, "Mode, Data & GitHub"),
    el("div", { class: "settings-fields" },
      el("label", { class: "settings-field" },
        el("span", null, "Default mode"),
        el("select", { name: "mode", value: cfg.mode },
          (cfg.modes ?? []).map((mode) => el("option", {
            value: mode,
            selected: mode === cfg.mode ? true : null,
          }, mode)),
        ),
      ),
      toggleField("Allow FHNW Planet Express", "fhnw_allowed", cfg.fhnw_allowed),
      toggleField("GitHub pull requests", "github.enabled", cfg.github?.enabled),
      toggleField("Copilot reviews", "github.copilot", cfg.github?.copilot),
      el("label", { class: "settings-field" },
        el("span", null, "Copilot review effort"),
        el("select", { name: "github.review_effort", value: cfg.github?.review_effort ?? "lite" },
          ["lite", "balanced", "max"].map((effort) => el("option", {
            value: effort,
            selected: (cfg.github?.review_effort ?? "lite") === effort ? true : null,
          }, effort)),
        ),
      ),
    ),
  );

  const powerSection = el("section", { class: "settings-section" },
    el("h3", null, "Concurrency, Batching & Power"),
    el("div", { class: "settings-fields" },
      numberField("Concurrent requests", "concurrency.requests", cfg.concurrency?.requests, { min: 1, step: 1 }),
      numberField("Concurrent builds", "concurrency.builds", cfg.concurrency?.builds, { min: 1, max: 32, step: 1 }),
      numberField("Review batch window (seconds)", "timing.review_batch_window", cfg.timing?.review_batch_window, { min: 0, step: 1 }),
      numberField("Review batch size (tasks)", "timing.review_batch_size", cfg.timing?.review_batch_size, { min: 1, max: 10, step: 1 }),
      toggleField("Keep computer awake while working", "computer.keep_awake", cfg.computer?.keep_awake),
      toggleField("Also keep awake with lid closed", "computer.keep_awake_lid", cfg.computer?.keep_awake_lid),
      numberField("Keep old job clones (days)", "computer.keep_days", cfg.computer?.keep_days, { min: 0.1, step: "any" }),
    ),
  );

  return el("form", { class: "settings-form" },
    el("div", { class: "settings-grid" }, providersSection, modeSection, powerSection),
    el("div", { class: "settings-actions" },
      el("button", { type: "button", class: "primary", "data-save-settings": true }, "Save settings"),
      el("span", { class: "quiet" }, "Toggling providers requires restarting `ai-council serve`."),
    ),
  );
}

/** Read the rendered settings form back into the JSON payload expected by POST /api/settings. */
export function readSettingsForm(form, cfg) {
  const byName = (name) => form.querySelector(`[name="${name}"]`);
  const attr = (node, name) => node?.getAttribute(name) ?? null;
  const map = (selector, key) => new Map(
    [...form.querySelectorAll(selector)].map((node) => [attr(node, key), node]),
  );

  const enabled = map("[data-provider-enabled]", "data-provider-enabled");
  const usage = map("[data-provider-usage]", "data-provider-usage");
  const daily = map("[data-provider-daily]", "data-provider-daily");
  const names = new Set((cfg?.providers ?? []).map((p) => p.name));
  for (const name of enabled.keys()) names.add(name);

  const providers = {};
  for (const name of names) {
    const entry = { enabled: CHECKBOX_VALUE(enabled.get(name)) };
    const usageNode = usage.get(name);
    if (usageNode) {
      const raw = INPUT_VALUE(usageNode);
      if (raw !== "") entry.max_usage = Number(raw) / 100;
    }
    const dailyNode = daily.get(name);
    if (dailyNode) {
      const raw = INPUT_VALUE(dailyNode);
      entry.max_per_day = raw === "" ? null : Number(raw);
    }
    providers[name] = entry;
  }

  return {
    mode: INPUT_VALUE(byName("mode")),
    fhnw_allowed: CHECKBOX_VALUE(byName("fhnw_allowed")),
    providers,
    concurrency: {
      requests: Number(INPUT_VALUE(byName("concurrency.requests"))),
      builds: Number(INPUT_VALUE(byName("concurrency.builds"))),
    },
    timing: {
      review_batch_window: Number(INPUT_VALUE(byName("timing.review_batch_window"))),
      review_batch_size: Number(INPUT_VALUE(byName("timing.review_batch_size"))),
    },
    github: {
      enabled: CHECKBOX_VALUE(byName("github.enabled")),
      copilot: CHECKBOX_VALUE(byName("github.copilot")),
      review_effort: INPUT_VALUE(byName("github.review_effort")),
    },
    computer: {
      keep_awake: CHECKBOX_VALUE(byName("computer.keep_awake")),
      keep_awake_lid: CHECKBOX_VALUE(byName("computer.keep_awake_lid")),
      keep_days: Number(INPUT_VALUE(byName("computer.keep_days"))),
    },
  };
}
