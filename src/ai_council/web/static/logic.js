// Pure functions: what the numbers and states mean for a person.

const STATES = {
  PENDING: ["Being prepared", "wait"],
  WAITING_DEPENDENCY: ["Waits for a task", "off"],
  READY: ["Next in line", "off"],
  RUNNING: ["Working", "busy"],
  WAITING_MESSAGE: ["Waits for an answer", "wait"],
  WAITING_QUOTA: ["Waits for the model", "wait"],
  VALIDATING: ["Checking", "busy"],
  REVIEWING: ["In review", "busy"],
  NEEDS_HELP: ["Needs help", "bad"],
  NEEDS_APPROVAL: ["Needs approval", "bad"],
  COMPLETED: ["Done", "good"],
  FAILED: ["Failed", "bad"],
  CANCELLED: ["Cancelled", "off"],
};
const ENDED = ["COMPLETED", "FAILED", "CANCELLED"];
const ASKING = ["question", "blocker", "review_request", "handoff"];

export const label = (state) => STATES[state]?.[0] ?? state;
export const tone = (state) => STATES[state]?.[1] ?? "off";
export const ended = (state) => ENDED.includes(state);
export const internal = (task) => ["review", "reply", "advice"].includes(task.kind);
export const role = (name) => name.replaceAll("_", " ");
export const plural = (n, one, many = `${one}s`) => `${n.toLocaleString("en")} ${n === 1 ? one : many}`;

/** 8 s, 3 min, 2 h 5 min, 3 d */
export function duration(seconds) {
  const s = Math.max(0, Math.floor(seconds));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min`;
  if (s < 86400) return `${Math.floor(s / 3600)} h ${Math.floor((s % 3600) / 60)} min`;
  return `${Math.floor(s / 86400)} d`;
}

/** 1,284 / 12.9K / 4.2M */
export function compact(n) {
  if (n < 10_000) return Math.round(n).toLocaleString("en");
  const [value, unit] = n < 999_950 ? [n / 1000, "K"] : [n / 1e6, "M"];
  return `${value.toFixed(1).replace(/\.0$/, "")}${unit}`;
}

export const clock = (at) => new Date(at * 1000).toLocaleTimeString("en-GB", { hour: "2-digit", minute: "2-digit" });

/** How far a job is, in tasks: {done, busy, bad, open, total}. */
export function parts(job, tasks) {
  const mine = tasks.filter((t) => t.job_id === job.id && !internal(t) && t.state !== "CANCELLED");
  const count = (kind) => mine.filter((t) => tone(t.state) === kind).length;
  const [done, busy, bad] = ["good", "busy", "bad"].map(count);
  return { done, busy, bad, open: mine.length - done - busy - bad, total: mine.length };
}

/** What a person has to decide or answer: {tasks, questions, pulls}; pulls are those with needs_person. A state from an
 *  older version has no `pulls`. */
export function needsYou(state) {
  const answered = new Set(state.messages.filter((m) => m.sender === "human").map((m) => m.reply_to));
  return {
    tasks: state.tasks.filter(
      (t) => !t.helped && (t.state === "NEEDS_HELP" || t.state === "NEEDS_APPROVAL"),
    ),
    questions: state.messages.filter((m) => m.recipient === "human" && ASKING.includes(m.type) && !answered.has(m.id)),
    pulls: (state.pulls ?? []).filter((p) => p.needs_person),
  };
}

/** The tasks to list. Ended and internal ones only on request; a parent of a listed task is always listed. */
export function visible(tasks, { job = null, showEnded = false, showInternal = false } = {}) {
  const wanted = tasks.filter(
    (t) => (!job || t.job_id === job) && (showInternal || !internal(t)) && (showEnded || !ended(t.state)),
  );
  const ids = new Set(wanted.map((t) => t.id));
  const byId = new Map(tasks.map((t) => [t.id, t]));
  for (const task of wanted) {
    for (let up = byId.get(task.parent_id); up && !ids.has(up.id); up = byId.get(up.parent_id)) ids.add(up.id);
  }
  return tasks.filter((t) => ids.has(t.id));
}
