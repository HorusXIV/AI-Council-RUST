import assert from "node:assert/strict";
import { test } from "node:test";

import { box } from "./dom.mjs";

const view = await import("../../src/ai_council/web/static/view.js");

const config = () => ({
  mode: "automatic",
  modes: ["automatic", "balanced", "quality"],
  fhnw_allowed: true,
  providers: [
    { name: "claude", kind: "claude", reach: "external", enabled: true, billing: "subscription", max_usage: 0.9, max_per_day: 5 },
    { name: "grok", kind: "grok", reach: "external", enabled: false, billing: "subscription", max_usage: 0.85, max_per_day: null },
    { name: "deepseek", kind: "openai_api", reach: "external", enabled: false, billing: "api", max_usage: null, max_per_day: null },
    { name: "planet-express", kind: "opencode", reach: "fhnw", enabled: true, billing: "local", max_usage: null, max_per_day: null },
  ],
  concurrency: { requests: 8, builds: 4 },
  timing: { review_batch_window: 45, review_batch_size: 4 },
  computer: { keep_awake: true, keep_awake_lid: false, keep_days: 14 },
  github: { enabled: false, copilot: false, review_effort: "lite" },
});

test("settings panel renders providers, mode, concurrency, batching and power controls", () => {
  const loading = view.settingsPanel(null);
  assert.ok(loading.classes.includes("quiet"));
  assert.ok(loading.textContent.includes("Loading"));

  const cfg = config();
  const panel = view.settingsPanel(cfg);
  const form = box(panel);
  assert.ok(panel.classes.includes("settings-form"));
  assert.equal(form.querySelectorAll(".settings-section").length, 3);
  assert.ok(form.textContent.includes("Providers (Senior & External Activation)"));
  assert.ok(form.textContent.includes("Mode, Data & GitHub"));
  assert.ok(form.textContent.includes("Concurrency, Batching & Power"));

  for (const name of ["claude", "grok", "deepseek", "planet-express"]) {
    const enabled = form.querySelector(`[data-provider-enabled="${name}"]`);
    assert.ok(enabled, `${name} has an enabled checkbox`);
    assert.equal(enabled.attrs.type, "checkbox");
    const daily = form.querySelector(`[data-provider-daily="${name}"]`);
    assert.ok(daily, `${name} has a daily cap input`);
  }
  assert.equal(form.querySelector('[data-provider-enabled="claude"]').getAttribute("checked"), "");
  assert.equal(form.querySelector('[data-provider-enabled="grok"]').getAttribute("checked"), null);
  assert.ok(form.textContent.includes("API-billed"));
  assert.ok(form.textContent.includes("API pay-as-you-go"));
  assert.ok(form.querySelector('[data-provider-usage="claude"]'));
  assert.ok(form.querySelector('[data-provider-usage="grok"]'));
  assert.equal(form.querySelector('[data-provider-usage="deepseek"]'), null);
  assert.equal(form.querySelector('[data-provider-usage="planet-express"]'), null);
  assert.equal(form.querySelector('[data-provider-usage="claude"]').attrs.value, "90");

  const mode = form.querySelector('select[name="mode"]');
  assert.deepEqual(mode.querySelectorAll("option").map((o) => o.attrs.value), ["automatic", "balanced", "quality"]);
  assert.ok(mode.querySelector('option[value="automatic"]').getAttribute("selected") !== null);
  for (const name of [
    "fhnw_allowed", "github.enabled", "github.copilot", "github.review_effort",
    "concurrency.requests", "concurrency.builds",
    "timing.review_batch_window", "timing.review_batch_size",
    "computer.keep_awake", "computer.keep_awake_lid", "computer.keep_days",
  ]) {
    assert.ok(form.querySelector(`[name="${name}"]`), `${name} control is rendered`);
  }
  assert.ok(form.querySelector("[data-save-settings]"));
  assert.ok(form.textContent.includes("restarting `ai-council serve`"));
});

test("readSettingsForm serializes toggles, percentages and cleared daily cap", () => {
  const cfg = config();
  const form = box(view.settingsPanel(cfg));

  form.querySelector('[data-provider-enabled="claude"]').removeAttribute("checked");
  form.querySelector('[data-provider-enabled="grok"]').setAttribute("checked", "");
  form.querySelector('[data-provider-usage="claude"]').setAttribute("value", "85");
  form.querySelector('[data-provider-daily="claude"]').setAttribute("value", "");
  form.querySelector('[data-provider-daily="grok"]').setAttribute("value", "12");
  form.querySelector('[name="fhnw_allowed"]').removeAttribute("checked");
  form.querySelector('[name="mode"]').setAttribute("value", "quality");
  form.querySelector('[name="concurrency.requests"]').setAttribute("value", "12");
  form.querySelector('[name="concurrency.builds"]').setAttribute("value", "6");
  form.querySelector('[name="timing.review_batch_window"]').setAttribute("value", "30");
  form.querySelector('[name="timing.review_batch_size"]').setAttribute("value", "6");
  form.querySelector('[name="computer.keep_awake"]').removeAttribute("checked");
  form.querySelector('[name="computer.keep_awake_lid"]').setAttribute("checked", "");
  form.querySelector('[name="computer.keep_days"]').setAttribute("value", "3.5");
  form.querySelector('[name="github.enabled"]').setAttribute("checked", "");
  form.querySelector('[name="github.copilot"]').setAttribute("checked", "");
  form.querySelector('[name="github.review_effort"]').setAttribute("value", "balanced");

  assert.deepEqual(view.readSettingsForm(form, cfg), {
    mode: "quality",
    fhnw_allowed: false,
    providers: {
      claude: { enabled: false, max_usage: 0.85, max_per_day: null },
      grok: { enabled: true, max_usage: 0.85, max_per_day: 12 },
      deepseek: { enabled: false, max_per_day: null },
      "planet-express": { enabled: true, max_per_day: null },
    },
    concurrency: { requests: 12, builds: 6 },
    timing: { review_batch_window: 30, review_batch_size: 6 },
    github: { enabled: true, copilot: true, review_effort: "balanced" },
    computer: { keep_awake: false, keep_awake_lid: true, keep_days: 3.5 },
  });
});

test("readSettingsForm works with real-browser NodeList (non-Array iterable)", () => {
  const cfg = config();
  const form = box(view.settingsPanel(cfg));
  const origAll = form.querySelectorAll.bind(form);
  form.querySelectorAll = (sel) => {
    const items = origAll(sel);
    const list = { length: items.length, [Symbol.iterator]: () => items[Symbol.iterator]() };
    items.forEach((v, i) => { list[i] = v; });
    return list;
  };
  const payload = view.readSettingsForm(form, cfg);
  assert.equal(payload.mode, "automatic");
  assert.equal(payload.providers.claude.enabled, true);
  assert.equal(payload.providers.grok.enabled, false);
});
