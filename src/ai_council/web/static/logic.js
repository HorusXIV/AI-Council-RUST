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

/** The RUNNING child review task of a REVIEWING parent task, or null when the review is queued or paused. */
export function activeReview(task, tasks) {
  if (task.state !== "REVIEWING" || !tasks) return null;
  return tasks.find((t) => t.parent_id === task.id && t.kind === "review" && t.state === "RUNNING") ?? null;
}

/** Effective {text, tone} for a task, distinguishing active review from queued/paused awaiting review. */
export function taskStatus(task, tasks) {
  if (task.state === "REVIEWING" && tasks) {
    return activeReview(task, tasks)
      ? { text: "In review", tone: "busy" }
      : { text: "Awaiting review", tone: "wait" };
  }
  return { text: label(task.state), tone: tone(task.state) };
}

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
  const count = (kind) => mine.filter((t) => taskStatus(t, tasks).tone === kind).length;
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

/** Deterministic avatar initials and palette slot (0..7, or "human" / "system") for an agent or sender name. */
export function avatar(name) {
  const clean = String(name || "?").replace(/^role:/, "");
  if (clean === "human") return { initials: "YOU", slot: "human" };
  if (clean === "orchestrator") return { initials: "OFF", slot: "system" };
  const base = clean.replace(/-\d+$/, "");
  const parts_ = base.split(/[_-]+/).filter(Boolean);
  const initials = parts_.length >= 2
    ? (parts_[0][0] + parts_[1][0]).toUpperCase()
    : base.slice(0, 2).toUpperCase();
  let hash = 0;
  for (let i = 0; i < base.length; i++) hash = (hash * 31 + base.charCodeAt(i)) >>> 0;
  return { initials: initials || "?", slot: String(hash % 8) };
}

/** Non-internal, non-cancelled task pipeline breakdown for the selected job (or all jobs). */
export function pipeline(tasks, job = null) {
  const mine = tasks.filter((t) => (!job || t.job_id === job) && !internal(t) && t.state !== "CANCELLED");
  const count = (...states) => mine.filter((t) => states.includes(t.state)).length;
  const reviewing = mine.filter((t) => t.state === "REVIEWING" && activeReview(t, tasks)).length;
  const awaitingReview = mine.filter((t) => t.state === "REVIEWING" && !activeReview(t, tasks)).length;
  return {
    working: count("RUNNING"),
    checking: count("VALIDATING"),
    reviewing,
    awaitingReview,
    ready: count("READY", "PENDING"),
    waiting: count("WAITING_DEPENDENCY", "WAITING_MESSAGE", "WAITING_QUOTA"),
    stuck: count("NEEDS_HELP", "NEEDS_APPROVAL", "FAILED"),
    done: count("COMPLETED"),
    total: mine.length,
  };
}

/** Messages for the group chat in chronological order (oldest first), filtered by job and chat mode:
 *  "all" (everything + coffee break), "bots" (agent-to-agent + coffee break), "coffee" (break room only),
 *  "open" (unread or unanswered questions/blockers). */
export function chatMessages(messages, { job = null, mode = "all", coffee = null } = {}) {
  const breakMsgs = (coffee?.messages ?? []).map((m) => ({
    id: `coffee-${m.seq}`,
    at: m.at,
    job_id: null,
    task_id: null,
    sender: m.sender,
    recipient: "break room",
    type: "coffee_break",
    body: m.text,
    reply_to: null,
    read: true,
    evidence: "inferred",
    refs: [],
    coffee: true,
  })).reverse();
  if (mode === "coffee") return breakMsgs;
  const answered = new Set(messages.filter((m) => m.reply_to).map((m) => m.reply_to));
  const filtered = messages.filter((m) => {
    if (job && m.job_id !== job) return false;
    if (mode === "bots") {
      return m.sender !== "human" && m.sender !== "orchestrator" && m.recipient !== "human";
    }
    if (mode === "open") {
      return (!m.read && m.recipient !== "human") || (ASKING.includes(m.type) && !answered.has(m.id));
    }
    return true;
  });
  const ordered = [...filtered].reverse();
  if (mode === "open" || !breakMsgs.length) return ordered;
  return [...ordered, ...breakMsgs].sort((a, b) => a.at - b.at);
}
