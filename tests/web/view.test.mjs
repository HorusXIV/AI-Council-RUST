import assert from "node:assert/strict";
import { test } from "node:test";

import { box } from "./dom.mjs";
import { NOW, detail, sample } from "./sample.mjs";

const view = await import("../../src/ai_council/web/static/view.js");
const texts = (found, selector) => found.querySelectorAll(selector).map((e) => e.textContent);
const buttons = (found) => found.querySelectorAll("button").map((b) => [b.textContent, b.attrs["data-action"], b.attrs["data-id"]]);
const NONE = { job: null, showEnded: false, showInternal: false };

test("a state is a word with a tone", () => {
  const mark = view.stateMark("NEEDS_HELP");
  assert.deepEqual([mark.tag, mark.classes, mark.textContent], ["span", ["state", "bad"], "Needs help"]);
});

test("the header says what the office does", () => {
  const state = sample();
  assert.equal(view.officeText(state), "Open, 2 workers busy, 4 tasks to go");
  state.office.pressure = "CPU load is 2.0 per core";
  state.workers.pop();
  state.tasks = state.tasks.slice(0, 1);
  assert.equal(view.officeText(state), "Open, 1 worker busy, 1 task to go. This computer is busy: CPU load is 2.0 per core");
  for (const [name, text] of [["paused", "Paused: running turns end, no new ones start"],
    ["stopped", "Stopped: nothing runs until you resume"], ["closed", "Closed: start it with `ai-council serve`"]]) {
    state.office.state = name;
    assert.equal(view.officeText(state), text);
  }
});

test("the header has the buttons that make sense", () => {
  const state = sample();
  const names = (s) => { state.office.state = s; return buttons(box(view.controls(state))).map((b) => b.slice(0, 2)); };
  const [pause, stop, resume] = [["Pause", "pause"], ["Stop everything", "stop"], ["Resume", "resume"]];
  assert.deepEqual(names("open"), [pause, stop]);
  assert.deepEqual(names("closed"), [pause, stop]);
  assert.deepEqual(names("paused"), [resume, stop]);
  assert.deepEqual(names("stopped"), [resume]);
});

test("what needs a person: open questions first, then tasks", () => {
  const found = box(view.needs(sample()));
  assert.deepEqual(texts(found, "h2"), ["Needs you"]);
  const items = found.querySelectorAll("li");
  assert.equal(items.length, 3); // the answered question is not among them
  assert.ok(items[0].textContent.includes("ada asks:"));
  assert.equal(items[0].querySelector(".reason").textContent, "Are codes <i>case-sensitive</i>?");
  const answer = items[0].querySelector(".compose").querySelector("[data-write]");
  assert.deepEqual([answer.textContent, answer.attrs["data-write"], answer.attrs["data-to"], answer.attrs["data-reply"]],
    ["Answer", "t-1", "ada", "m-3"]);
  assert.equal(items[0].querySelector("textarea").attrs["aria-label"], "Answer to ada");
  assert.deepEqual(buttons(items[1]).slice(1), [["Try again", "retry", "t-2"], ["Give up", "cancel", "t-2"]]);
  assert.equal(items[1].querySelector("[data-open]").attrs["data-open"], "t-2");
  assert.ok(items[1].querySelector(".reason").textContent.includes("second line"));
  assert.deepEqual(buttons(items[2]).slice(1), [["Approve", "approve", "t-4"], ["Reject", "reject", "t-4"]]);
  const calm = sample();
  calm.tasks = calm.messages = [];
  assert.equal(view.needs(calm), null);
});

test("jobs show their progress and can be selected", () => {
  const found = box(view.jobs(sample(), "j-2"));
  const [first, second] = found.querySelectorAll(".job");
  assert.deepEqual([first.attrs["data-job"], first.attrs["aria-pressed"]], ["j-1", "false"]);
  assert.deepEqual([second.attrs["data-job"], second.attrs["aria-pressed"]], ["", "true"]);
  assert.equal(first.querySelector("strong").textContent, "Add discount codes <b>now</b>");
  assert.ok(first.textContent.endsWith("1 of 5 done, 1 in progress, 2 need a look"));
  assert.ok(second.textContent.endsWith("Finished: 1 of 1 done"));
  const bar = first.querySelector(".bar").querySelectorAll("i").map((i) => [i.classes[0], Number(i.attrs["style:flex-grow"])]);
  assert.deepEqual(bar, [["good", 1], ["busy", 1], ["bad", 2], [undefined, 1]]);
  assert.deepEqual(second.querySelector(".bar").querySelectorAll("i").length, 1);
  assert.equal(view.jobs({ ...sample(), jobs: [] }, null), null);
});

test("tasks are listed as a tree", () => {
  const found = box(view.tasks(sample(), NONE));
  const rows = found.querySelectorAll(".task");
  assert.deepEqual(rows.map((r) => r.attrs["data-open"]), ["t-1", "t-2", "t-4", "t-6"]);
  assert.deepEqual(rows.map((r) => Number(r.attrs["style:--depth"])), [0, 1, 0, 0]);
  assert.equal(rows[0].querySelector(".title").textContent, "Parse discount codes");
  assert.equal(rows[0].querySelector("[data-since]").attrs["data-since"], String(NOW - 200));
  assert.ok(rows[0].textContent.includes("ada"));
  assert.equal(rows[0].querySelector(".why"), null);
  assert.equal(rows[1].querySelector(".why").textContent, "after 3 attempts: validation failed");
  assert.equal(rows[3].querySelector(".why"), null);
  assert.deepEqual(texts(found, ".group"), []); // only one job is shown
  const all = box(view.tasks(sample(), { ...NONE, showEnded: true, showInternal: true }));
  assert.equal(all.querySelectorAll(".task").length, 7);
  assert.deepEqual(texts(all, ".group"), ["Add discount codes <b>now</b>", "Fix the footer"]);
  assert.equal(box(view.tasks(sample(), { ...NONE, job: "j-2" })).querySelector(".empty").textContent, "Nothing open here.");
  assert.equal(box(view.tasks({ ...sample(), tasks: [] }, NONE)).textContent, "No tasks yet. Start one with `ai-council run`.");
});

test("busy workers sit in front", () => {
  const desks = box(view.workers(sample())).querySelector(".desks").querySelectorAll(".desk");
  assert.deepEqual(desks.map((d) => d.querySelector("strong").textContent), ["ada", "ben-2", "grace"]);
  assert.deepEqual(desks.map((d) => d.classes.includes("busy")), [true, true, false]);
  assert.equal(desks[0].querySelector("[data-open]").textContent, "Parse discount codes");
  assert.equal(desks[0].querySelector("[data-since]").attrs["data-since"], String(NOW - 200));
  assert.ok(desks[0].textContent.endsWith("12 requests, 48.2K tokens"));
  assert.ok(desks[1].textContent.includes("junior developer, extra"));
  assert.ok(desks[1].textContent.endsWith("1 request, 900 tokens"));
  assert.ok(desks[2].textContent.includes("Free") && desks[2].textContent.includes("2 unread messages"));
});

test("models show load, speed and use", () => {
  const rows = box(view.providers(sample())).querySelector(".table").querySelectorAll("tr").slice(1).map((r) => [r, texts(r, "td")]);
  assert.deepEqual(rows[0][1].slice(0, 6), ["planet-express", "available", "6 of 12, 3 waiting", "85 tokens/s", "92 tokens/s", "1,204 requests, 4.2M tokens"]);
  assert.ok(rows[1][1][1].includes("again in about 5 min") && rows[1][1][1].includes("usage limit reached"));
  assert.deepEqual(rows[1][1].slice(2, 5), ["–", "–", "–"]);
  assert.equal(rows[2][1][5], "1 request, 100 tokens");
  assert.deepEqual(rows.map(([r]) => r.querySelector(".state").classes[1]), ["good", "wait", "off"]);
  assert.deepEqual(rows.map(([r]) => buttons(r)[0]), [["Pause", "pause", "planet-express"], ["Pause", "pause", "claude"], ["Resume", "resume", "codex"]]);
  const known = sample();
  known.providers[1].reset_known = true;
  assert.ok(box(view.providers(known)).textContent.includes("again in 5 min"));
});

test("messages and events follow the chosen job", () => {
  const state = sample();
  const all = box(view.messages(state, null)).querySelector(".feed").querySelectorAll("li");
  assert.equal(all.length, 4);
  assert.equal(all[0].querySelector(".body").textContent, "Are codes <i>case-sensitive</i>?");
  assert.ok(all[0].textContent.includes("ada to human") && !all[0].textContent.includes("unread"));
  assert.ok(all[3].textContent.includes("review request, unread"));
  assert.equal(all[3].querySelector("[data-open]"), null);
  assert.equal(all[0].querySelector("[data-open]").textContent, "Parse discount codes");
  assert.equal(box(view.messages(state, "j-2")).querySelectorAll("li").length, 1);
  assert.equal(box(view.messages(state, "j-9")).textContent, "No messages yet.");
  const events = box(view.events(state, "j-1")).querySelectorAll("li");
  assert.equal(events.length, 2);
  assert.equal(events[0].querySelector(".good").textContent, "Done: Read the old code");
  assert.equal(events[0].querySelector("[data-open]").attrs["data-open"], "t-5");
  assert.equal(events[1].querySelector("[data-open]"), null);
  assert.equal(box(view.events({ ...state, events: [] }, null)).textContent, "Nothing has happened yet.");
});

test("the side panel shows everything about a task as text", () => {
  const found = box(view.detail(detail()));
  assert.equal(found.querySelector("h2").textContent, "Write tests for expired codes");
  assert.ok(found.querySelector("[data-close]"));
  assert.deepEqual(texts(found, "h3"), ["What to do", "Attempts", "Last check", "Change", "Answer", "Messages"]);
  assert.ok(texts(found, "pre").includes("Use <script>alert(1)</script> as text"));
  const facts = Object.fromEntries(texts(found, "dt").map((name, i) => [name, texts(found, "dd")[i]]));
  assert.deepEqual([facts["Failed attempts"], facts.Agent, facts.Risk, facts.Checks], ["3 of 3", "ben-2", "medium", "pytest -q"]);
  assert.ok(!("Must be true" in facts));
  const cells = found.querySelector("table").querySelectorAll("tr").slice(1).map((r) => texts(r, "td"));
  assert.deepEqual([cells[0][0], cells[0][1], cells[0][3], cells[0][4], cells[0][5]], ["1", "ben-2", "3 min", "1,500", "51K"]);
  assert.ok(cells[0][2].startsWith("error") && cells[0][2].includes("boom"));
  assert.equal(cells[1][2], "running");
  assert.equal(found.querySelector("table").querySelector("[data-since]").attrs["data-since"], String(NOW - 20));
  assert.ok(found.textContent.includes("Failed"));
  assert.deepEqual(buttons(found).filter((b) => b[1]), [["Try again", "retry", "t-2"], ["Give up", "cancel", "t-2"]]);
  const send = found.querySelector("[data-write]");
  assert.deepEqual([send.textContent, send.attrs["data-write"], send.attrs["data-to"], send.attrs["data-reply"]], ["Send", "t-2", "ben-2", undefined]);
});

test("the side panel leaves out what there is not", () => {
  const plain = detail();
  Object.assign(plain, { specification: "", attempts: [], validation: null, validation_passed: null, result: "", patch: "", messages: [] });
  Object.assign(plain.task, { state: "RUNNING", agent_id: null, reason: "" });
  const found = box(view.detail(plain));
  assert.deepEqual(texts(found, "h3").filter((t) => t !== "Messages"), []);
  assert.deepEqual(buttons(found).filter((b) => b[1]), [["Cancel task", "cancel", "t-2"]]);
  assert.equal(found.querySelector("textarea"), null);
  plain.task.state = "COMPLETED";
  plain.task.agent_id = "ada";
  const done = box(view.detail(plain));
  assert.deepEqual(buttons(done).filter((b) => b[1]), []);
  assert.equal(done.querySelector("textarea"), null);
});

test("a diff is coloured by line", () => {
  const lines = view.diff(detail().patch).querySelectorAll("span");
  assert.deepEqual(lines.map((l) => l.classes[0]), ["file", "file", "file", undefined, "del", "add", undefined]);
  assert.equal(lines[5].textContent.trimEnd(), "+new");
});

test("what is left of a subscription", () => {
  const rows = view.providers(sample()).querySelector("tbody").querySelectorAll("tr").map((r) => texts(r, "td")[6]);
  assert.deepEqual(rows, ["–", "–", "5 hours: 60% left7 days: 98% left"]);
});
