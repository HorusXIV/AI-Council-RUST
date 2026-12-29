// Turns the state of the office into elements. Every function only builds and returns elements (or null for nothing).
// Clicks are handled in app.js, which looks at these attributes of a button:
//   data-action="retry" data-id="t-1"   an action of the office: pause, resume, stop, approve, reject, retry, cancel
//   data-open="t-1"                     show the task in the side panel
//   data-job="j-1"                      show only this job; "" shows all
//   data-write="t-1"                    send the text of the textarea in the same .compose element about this task,
//                                       with data-to="<agent>" and, for an answer, data-reply="<message id>"
// A time that must keep running is <span data-since="<unix seconds>">; app.js fills in the text, such as "3 min".

import { el, linkable } from "./el.js";
import { clock, compact, duration, ended, internal, label, needsYou, parts, plural, role, tone, visible } from "./logic.js";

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

function taskRow(state, task) {
  const worker = state.workers.find((w) => w.task_id === task.id);
  const since = task.state === "RUNNING" ? (worker?.since ?? null) : null;
  const t = tone(task.state);
  const showWhy = task.reason && (t === "bad" || t === "wait" || task.state === "READY");
  return el("button", { class: "task", "data-open": task.id, vars: { "--depth": task.depth } },
    stateMark(task.state),
    el("span", { class: "title" }, task.title),
    task.agent_id || since != null
      ? el("span", { class: "quiet" }, task.agent_id, since != null ? [" ", timeSpan(since, state.now)] : null)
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
        el("div", { class: "quiet" }, job.project),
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

/** The desks: a <div class="desks"> with one <article class="desk"> per worker, busy ones (also class "busy") first,
 *  each group in the given order. A desk shows .name with the id in <strong> and, at the right, for busy ones the
 *  data-since span; the role (class "quiet", through `role`); for busy ones the title of their task as a data-open
 *  button of class "link" and a line of class "quiet" such as "12 requests, 48.2K tokens"; for free ones "Free"
 *  (class "quiet") and, if they have unread messages, "2 unread messages". Extra workers have the word "extra" after
 *  their role: "junior developer, extra". */
export function workers(state) {
  const busy = (w) => Boolean(w.task_id);
  const ordered = [...state.workers.filter(busy), ...state.workers.filter((w) => !busy(w))];
  return el("div", { class: "desks" }, ordered.map((w) => {
    const task = w.task_id ? state.tasks.find((t) => t.id === w.task_id) : null;
    return el("article", { class: busy(w) ? "desk busy" : "desk" },
      el("div", { class: "name" },
        el("strong", null, w.id),
        busy(w) && w.since != null ? timeSpan(w.since, state.now) : null,
      ),
      el("div", { class: "quiet" }, role(w.role) + (w.extra ? ", extra" : "")),
      busy(w)
        ? [
          task ? el("button", { class: "link", "data-open": task.id }, task.title) : null,
          el("div", { class: "quiet" }, `${plural(w.requests, "request")}, ${compact(w.tokens)} tokens`),
        ]
        : [
          el("div", { class: "quiet" }, "Free"),
          w.unread ? el("div", { class: "quiet" }, plural(w.unread, "unread message")) : null,
        ],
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
      el("td", null, p.left?.length ? p.left.map((line) => el("div", null, line)) : "–"),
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
export function detail(found) {
  const task = found.task;
  const panels = [];
  panels.push(el("div", { class: "top" },
    el("div", null, el("h2", null, task.title), stateMark(task.state)),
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
