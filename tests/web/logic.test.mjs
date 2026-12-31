import assert from "node:assert/strict";
import { test } from "node:test";

import "./dom.mjs";
import { sample } from "./sample.mjs";

const logic = await import("../../src/ai_council/web/static/logic.js");
const { el } = await import("../../src/ai_council/web/static/el.js");

test("times and numbers are short", () => {
  assert.deepEqual([0, 59, 60, 7500, 200_000].map(logic.duration), ["0 s", "59 s", "1 min", "2 h 5 min", "2 d"]);
  assert.deepEqual([0, 1284, 12_900, 51_000, 999_999, 4_200_000].map(logic.compact), ["0", "1,284", "12.9K", "51K", "1M", "4.2M"]);
});

test("progress counts neither reviews nor cancelled tasks", () => {
  const { jobs, tasks } = sample();
  assert.deepEqual(logic.parts(jobs[0], tasks), { done: 1, busy: 1, bad: 2, open: 1, total: 5 });
  assert.equal(logic.parts(jobs[0], [{ ...tasks[0], state: "CANCELLED" }]).total, 0);
});

test("the parent of a listed task is listed too", () => {
  const tasks = sample().tasks;
  tasks[0].state = "COMPLETED";
  assert.deepEqual(logic.visible(tasks).map((t) => t.id), ["t-1", "t-2", "t-4", "t-6"]);
});

test("a task that a senior agent helps does not need the person", () => {
  const state = sample();
  const before = logic.needsYou(state).tasks.map((t) => t.id);
  assert.ok(before.length > 0);
  state.tasks.find((t) => t.id === before[0]).helped = true;
  assert.deepEqual(logic.needsYou(state).tasks.map((t) => t.id), before.slice(1));
});

test("elements never come from text", () => {
  assert.throws(() => el("a", { href: "javascript:x" }));
  assert.throws(() => el("div", { innerHTML: "x" }));
  assert.throws(() => el("div", { onclick: "x" }));
  assert.equal(el("p", { hidden: true, title: null }, "<b>", 5, null, [false, "x"]).textContent, "<b>5x");
});

test("queued or paused reviews show as awaiting review instead of busy", () => {
  const { jobs, tasks } = sample();
  // t-1 is switched to REVIEWING; its child t-3 is a READY review (not yet running)
  tasks[0].state = "REVIEWING";
  assert.deepEqual(logic.taskStatus(tasks[0], tasks), { text: "Awaiting review", tone: "wait" });
  assert.equal(logic.parts(jobs[0], tasks).busy, 0);
  assert.deepEqual([logic.pipeline(tasks, "j-1").reviewing, logic.pipeline(tasks, "j-1").awaitingReview], [0, 1]);

  // Once the child review is actually RUNNING, it is actively In review and busy
  tasks[2].state = "RUNNING";
  tasks[2].agent_id = "rosa";
  assert.deepEqual(logic.taskStatus(tasks[0], tasks), { text: "In review", tone: "busy" });
  assert.equal(logic.parts(jobs[0], tasks).busy, 1);
  assert.deepEqual([logic.pipeline(tasks, "j-1").reviewing, logic.pipeline(tasks, "j-1").awaitingReview], [1, 0]);
});
