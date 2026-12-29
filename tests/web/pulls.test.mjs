import assert from "node:assert/strict";
import { test } from "node:test";

import { box } from "./dom.mjs";
import { sample } from "./sample.mjs";

const view = await import("../../src/ai_council/web/static/view.js");
const { el } = await import("../../src/ai_council/web/static/el.js");
const { needsYou } = await import("../../src/ai_council/web/static/logic.js");
const texts = (found, selector) => found.querySelectorAll(selector).map((e) => e.textContent);
const pull = (more = {}) => ({
  job_id: "j-1", number: 12, url: "https://github.com/lea/shop/pull/12", title: "feat: add <b>codes</b>",
  needs_person: false, over: false, doing: "waits for Copilot", note: "", ...more,
});
const stuck = pull({ needs_person: true, doing: "needs you", note: "max asked for changes" });
const calm = () => ({ ...sample(), tasks: [], messages: [] });

test("a link leads only to GitHub", () => {
  const link = view.pullLink(pull());
  assert.deepEqual([link.tag, link.textContent, link.attrs.href, link.attrs.target, link.attrs.rel],
    ["a", "feat: add <b>codes</b>", "https://github.com/lea/shop/pull/12", "_blank", "noreferrer"]);
  for (const url of ["", "javascript:alert(1)", "https://github.com.evil.org/x", "http://github.com/x"]) {
    assert.equal(view.pullLink(pull({ url })).tag, "span");
    assert.throws(() => el("a", { href: url }), /not allowed/);
  }
});

test("a pull request that only a person can go on with", () => {
  assert.equal(view.needs({ ...calm(), pulls: [pull()] }), null);
  assert.equal(view.needs(calm()), null);
  const found = box(view.needs({ ...calm(), pulls: [pull(), stuck] }));
  assert.equal(found.querySelectorAll("li").length, 1);
  assert.equal(found.querySelector("a").textContent, stuck.title);
  assert.deepEqual(texts(found, ".reason"), ["max asked for changes"]);
  assert.deepEqual(needsYou({ ...calm(), pulls: [pull(), stuck] }).pulls, [stuck]);
});

test("the card of a job says what happens with its pull request", () => {
  const lines = (pulls) => texts(box(view.jobs({ ...sample(), pulls }, null)).querySelectorAll("li")[0], ".quiet").slice(2);
  assert.deepEqual(lines([pull()]), ["Pull request 12 waits for Copilot"]);
  assert.deepEqual(lines([pull({ number: null, url: "", doing: "is opened when the work is finished" })]),
    ["Pull request is opened when the work is finished"]);
  assert.deepEqual(lines([pull({ over: true, doing: "is merged" })]), ["Pull request 12 is merged"]);
  assert.deepEqual(lines([pull({ over: true, number: null, doing: "was not needed" })]), []);
  assert.deepEqual([lines([]), lines(undefined), lines([pull({ job_id: "j-2" })])], [[], [], []]);
  const card = box(view.jobs({ ...sample(), pulls: [stuck] }, null));
  assert.equal(card.querySelector(".quiet.bad").textContent, "Pull request 12 needs you");
});
