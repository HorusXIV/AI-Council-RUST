// A small office in the middle of its work.
export const NOW = 1_798_540_000;

const task = (id, title, state, more = {}) => ({
  id, title, state, job_id: "j-1", parent_id: null, depth: 0, kind: "implement", role: "junior_developer", reason: "",
  agent_id: null, attempts: 0, max_attempts: 3, depends_on: [], created_at: NOW - 900, updated_at: NOW - 60, ...more,
});
const worker = (id, role, more = {}) => ({
  id, role, provider: "planet-express", model: "dsv41-flash", extra: false, task_id: null, since: null, requests: 0,
  tokens: 0, turns: 0, unread: 0, ...more,
});
const message = (id, sender, recipient, type, body, more = {}) => ({
  id, sender, recipient, type, body, at: NOW - 300, job_id: "j-1", task_id: "t-1", reply_to: null, read: false, ...more,
});

export const sample = () => ({
  now: NOW,
  office: { state: "open", pressure: null },
  jobs: [
    { id: "j-1", project: "shop", objective: "Add discount codes <b>now</b>", state: "ACTIVE", created_at: NOW - 900,
      deadline: null, done: 1, total: 5, branch: "council/j-1/integration" },
    { id: "j-2", project: "site", objective: "Fix the footer", state: "FINISHED", created_at: NOW - 9000, deadline: null,
      done: 1, total: 1, branch: "council/j-2/integration" },
  ],
  tasks: [
    task("t-1", "Parse discount codes", "RUNNING", { agent_id: "ada", attempts: 1, reason: "tried again" }),
    task("t-2", "Write tests for expired codes", "NEEDS_HELP", { parent_id: "t-1", depth: 1, agent_id: "ben-2",
      attempts: 3, reason: "after 3 attempts: validation failed\nsecond line" }),
    task("t-3", "Review: Parse discount codes", "READY", { parent_id: "t-1", depth: 1, kind: "review" }),
    task("t-4", "Remove the old table", "NEEDS_APPROVAL", { agent_id: "ben", reason: "needs a premium review" }),
    task("t-5", "Read the old code", "COMPLETED", { agent_id: "otto" }),
    task("t-6", "Show the discount", "WAITING_DEPENDENCY", { depends_on: ["t-1"], reason: "hidden" }),
    task("t-7", "Fix the footer", "COMPLETED", { job_id: "j-2" }),
  ],
  workers: [
    worker("grace", "junior_tester", { unread: 2 }),
    worker("ada", "junior_developer", { task_id: "t-1", since: NOW - 200, requests: 12, tokens: 48_200 }),
    worker("ben-2", "junior_developer", { extra: true, task_id: "t-2", since: NOW - 20, requests: 1, tokens: 900 }),
  ],
  providers: [
    { name: "planet-express", reach: "fhnw", state: "available", detail: "", next_try: null, reset_known: false, limit: 12,
      in_flight: 6, waiting: 3, speed: 84.6, normal_speed: 92.2, requests_24h: 1204, tokens_24h: 4_200_000 },
    { name: "claude", reach: "external", state: "waiting", detail: "usage limit reached", next_try: NOW + 300,
      reset_known: false, limit: null, in_flight: 0, waiting: 0, speed: null, normal_speed: null, requests_24h: 0, tokens_24h: 0 },
    { name: "codex", reach: "external", state: "paused", detail: "", next_try: null, reset_known: false, limit: null,
      in_flight: 0, waiting: 0, speed: null, normal_speed: null, requests_24h: 1, tokens_24h: 100,
      left: ["5 hours: 60% left", "7 days: 98% left"] },
  ],
  speed: { "planet-express": points() },
  messages: [
    message("m-3", "ada", "human", "question", "Are codes <i>case-sensitive</i>?"),
    message("m-2", "ben", "human", "blocker", "old question"),
    message("m-4", "human", "ben", "answer", "yes", { reply_to: "m-2", read: true }),
    message("m-1", "ada", "grace", "review_request", "Please look", { job_id: "j-2", task_id: "t-gone" }),
  ],
  events: [
    { seq: 9, at: NOW - 5, text: "Done: Read the old code", level: "good", job_id: "j-1", task_id: "t-5" },
    { seq: 8, at: NOW - 9, text: "claude does not answer", level: "bad", job_id: null, task_id: null },
    { seq: 7, at: NOW - 99, text: "Job finished", level: "info", job_id: "j-2", task_id: null },
  ],
});

export function points() {
  const speeds = [null, 90, 92, null, 80, 85];
  const flight = [0, 4, 8, 0, 11, 9];
  return speeds.map((speed, i) => ({ at: NOW - 60 * (5 - i), speed, in_flight: flight[i], answers: speed ? flight[i] * 2 : 0 }));
}

export const detail = () => ({
  task: sample().tasks[1],
  specification: "Use <script>alert(1)</script> as text",
  permitted_paths: ["src/**", "tests/**"],
  checks: ["pytest -q"],
  acceptance_criteria: [],
  risk: "medium",
  data_policy: "local_only",
  attempts: [
    { id: "a-1", number: 1, agent_id: "ben-2", started_at: NOW - 400, ended_at: NOW - 200, outcome: "error", detail: "boom",
      requests: 1500, tokens: 51_000 },
    { id: "a-2", number: 2, agent_id: "ben-2", started_at: NOW - 20, ended_at: null, outcome: null, detail: "", requests: 1, tokens: 9 },
  ],
  validation: "`pytest -q` failed",
  validation_passed: false,
  result: "I am done",
  patch: "diff --git a/x b/x\n--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n same",
  messages: [sample().messages[0]],
});
