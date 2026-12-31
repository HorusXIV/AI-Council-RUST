import assert from "node:assert/strict";
import { test } from "node:test";

import { box } from "./dom.mjs";
import { NOW, detail, sample } from "./sample.mjs";

const logic = await import("../../src/ai_council/web/static/logic.js");
const view = await import("../../src/ai_council/web/static/view.js");

test("avatar produces deterministic initials and slots", () => {
  assert.deepEqual(logic.avatar("human"), { initials: "YOU", slot: "human" });
  assert.deepEqual(logic.avatar("orchestrator"), { initials: "OFF", slot: "system" });
  assert.equal(logic.avatar("ada").initials, "AD");
  assert.equal(logic.avatar("ada-2").slot, logic.avatar("ada").slot);
  assert.equal(logic.avatar("ben").initials, "BE");
});

test("group chat orders oldest-first, quotes replies, shows refs and filters bots-only", () => {
  const state = sample();
  state.messages.unshift({
    id: "m-5", sender: "grace", recipient: "ada", type: "answer", body: "Looks good",
    at: NOW - 10, job_id: "j-1", task_id: "t-1", reply_to: "m-3", read: false,
    evidence: "observed", refs: ["src/a.py:12"],
  });
  const all = box(view.chat(state, { job: "j-1", mode: "all" })).querySelectorAll(".chat-msg");
  assert.equal(all.length, 4);
  // Oldest first: m-4 (human), m-2 (ben), m-3 (ada), m-5 (grace)
  assert.equal(all[0].attrs["data-msg"], "m-4");
  assert.ok(all[0].classes.includes("mine"));
  const last = all[3];
  assert.equal(last.attrs["data-msg"], "m-5");
  assert.ok(last.querySelector(".chat-quote").textContent.includes("ada:"));
  assert.equal(last.querySelector(".ref").textContent, "src/a.py:12");
  assert.ok(last.querySelector(".badge").textContent === "observed");

  const botsOnly = box(view.chat(state, { job: null, mode: "bots" })).querySelectorAll(".chat-msg");
  assert.deepEqual(botsOnly.map((el) => el.attrs["data-msg"]), ["m-1", "m-5"]);
  assert.equal(box(view.chat({ ...state, messages: [] }, { mode: "bots" })).textContent, "No bot-to-bot messages yet.");
});

test("chat composer lists open non-internal tasks and workers", () => {
  const state = sample();
  const form = box(view.chatComposer(state, "j-1"));
  assert.ok(form.querySelector("[data-chat-send]"));
  assert.equal(form.querySelectorAll("select").length, 2);
  assert.equal(view.chatComposer(state, "j-2"), null);
});

test("overview summary shows active workers, pipeline pills, throughput and decisions", () => {
  const state = sample();
  state.decisions = [
    { id: "d-1", job_id: "j-1", task_id: "t-1", author: "vera", title: "Use SQLite", body: "Simple.", at: NOW - 50 },
  ];
  const found = box(view.summary(state, "j-1"));
  assert.equal(found.querySelectorAll(".kpi").length, 4);
  assert.ok(found.textContent.includes("2 / 3"));
  assert.ok(found.textContent.includes("1 Working"));
  assert.ok(found.textContent.includes("1 decision"));
});

test("decisions panel filters by job and shows empty state", () => {
  const state = sample();
  state.decisions = [
    { id: "d-1", job_id: "j-1", task_id: "t-1", author: "vera", title: "Use SQLite", body: "Simple.", at: NOW - 50 },
    { id: "d-2", job_id: "j-2", task_id: null, author: "ada", title: "Footer copy", body: "Short.", at: NOW - 90 },
  ];
  const j1 = box(view.decisions(state, "j-1")).querySelectorAll(".decision-item");
  assert.equal(j1.length, 1);
  assert.ok(j1[0].textContent.includes("Use SQLite"));
  assert.equal(j1[0].querySelector("[data-open]").attrs["data-open"], "t-1");
  assert.equal(box(view.decisions(state, "j-9")).textContent, "No decisions recorded yet.");
});

test("task detail renders clickable dependency buttons when present", () => {
  const d = detail();
  d.task = { ...d.task, depends_on: ["t-1", "t-5"] };
  const found = box(view.detail(d));
  const deps = found.querySelector(".dep-links").querySelectorAll("[data-open]");
  assert.deepEqual(deps.map((b) => b.attrs["data-open"]), ["t-1", "t-5"]);
});

test("coffee break button, banner, chat messages and worker badge", () => {
  const state = sample();
  assert.equal(view.coffeeBanner(state), null);
  assert.equal(view.coffeeControl(state).attrs["data-action"], "coffee_break");

  state.coffee = {
    active: true,
    started_at: NOW - 60,
    until: NOW + 240,
    participants: ["grace", "iris"],
    messages: [{ seq: 99, at: NOW - 5, sender: "grace", text: "Need another mug!" }],
  };
  state.workers[0].on_break = true;

  assert.equal(view.coffeeControl(state).attrs["data-action"], "end_coffee_break");
  const banner = box(view.coffeeBanner(state));
  assert.ok(banner.textContent.includes("grace, iris") && banner.textContent.includes("4 min left"));

  const onlyCoffee = box(view.chat(state, { mode: "coffee" })).querySelectorAll(".chat-msg");
  assert.equal(onlyCoffee.length, 1);
  assert.ok(onlyCoffee[0].classes.includes("coffee") && onlyCoffee[0].textContent.includes("Need another mug!"));

  const desks = box(view.workers(state)).querySelectorAll(".desk");
  assert.ok(desks[2].classes.includes("coffee") && desks[2].textContent.includes("On coffee break"));
});

test("staffTable lists all workers with models and status, and jobFilterBar shows active filter", () => {
  const state = sample();
  const table = box(view.staffTable(state));
  const rows = table.querySelector("tbody").querySelectorAll("tr");
  assert.equal(rows.length, 3);
  assert.ok(rows[0].textContent.includes("ada") && rows[0].textContent.includes("planet-express / dsv41-flash"));
  assert.equal(table.querySelector(".mem-peek"), null);
  assert.equal(view.jobFilterBar(state, null), null);
  const bar = box(view.jobFilterBar(state, "j-1"));
  assert.ok(bar.textContent.includes("Job: shop") && bar.querySelector('[data-job=""]'));

  state.workers[0].memory = {
    past_work: "Ported parser cleanly.",
    last_break: "Joked with ben about espresso.",
    recent_work: ["[11:20] Completed unit tests"],
  };
  const withMem = box(view.staffTable(state));
  const peek = withMem.querySelector(".mem-peek");
  assert.ok(peek);
  assert.ok(peek.textContent.includes("Ported parser cleanly."));
  assert.ok(peek.textContent.includes("Completed unit tests"));
  assert.ok(peek.textContent.includes("espresso"));
});

test("task rows show awaiting review without finished author when no reviewer is running", () => {
  const state = sample();
  state.tasks[0].state = "REVIEWING";
  state.tasks[0].reason = "needs a premium review";
  state.workers[1].task_id = null; // ada is free while paused

  const pausedRow = box(view.tasks(state, { job: "j-1", showEnded: false, showInternal: false })).querySelector(".task");
  assert.equal(pausedRow.querySelector(".state").textContent, "Awaiting review");
  assert.ok(pausedRow.querySelector(".state").classes.includes("wait"));
  assert.ok(!pausedRow.textContent.includes("ada"));
  assert.ok(pausedRow.querySelector(".why").textContent.includes("needs a premium review"));

  // Now rosa actually picks up the child review t-3
  state.tasks[2].state = "RUNNING";
  state.tasks[2].agent_id = "rosa";
  state.workers.push({ id: "rosa", role: "senior_reviewer", provider: "antigravity", model: "m", extra: false, task_id: "t-3", since: NOW - 45, requests: 1, tokens: 500, turns: 1, unread: 0 });
  const activeRow = box(view.tasks(state, { job: "j-1", showEnded: false, showInternal: false })).querySelector(".task");
  assert.equal(activeRow.querySelector(".state").textContent, "In review");
  assert.ok(activeRow.querySelector(".state").classes.includes("busy"));
  assert.ok(activeRow.textContent.includes("rosa"));
  assert.equal(activeRow.querySelector("[data-since]").attrs["data-since"], String(NOW - 45));
});

test("providers table displays configured max_usage ceiling in Subscription column", () => {
  const state = sample();
  state.providers[2].max_usage = 0.9;
  const rows = box(view.providers(state)).querySelector("tbody").querySelectorAll("tr");
  assert.ok(rows[2].textContent.includes("cap 90%"));
});

test("workers groups seniors and juniors when multiple tiers are configured", () => {
  const state = sample();
  state.workers.push(
    { id: "vera", role: "chief_architect", provider: "claude", model: "opus", extra: false, task_id: null, since: null, requests: 0, tokens: 0, turns: 2, unread: 0 },
    { id: "hugo", role: "senior_engineer", provider: "antigravity-3p", model: "claude-sonnet-5-5-high", extra: false, task_id: "t-4", since: NOW - 10, requests: 1, tokens: 500, turns: 1, unread: 0 },
  );
  const found = box(view.workers(state));
  const groups = found.querySelectorAll(".desk-group");
  assert.deepEqual(groups.map((g) => g.querySelector("h3").textContent), ["Architects & Reviewers", "Senior Engineers", "Juniors"]);
  assert.ok(groups[1].textContent.includes("1 / 1 busy") && groups[1].textContent.includes("hugo"));
  assert.ok(groups[2].textContent.includes("2 / 3 busy"));
});
