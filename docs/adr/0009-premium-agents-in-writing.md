# 9. Premium agents are consulted in writing

**Decision.** Claude, Codex and Gemini get a text and return one filled-in form: a plan, a review, advice or an answer.
They have no tools. Their official programs run in a box that shows only a login: no repository, no other file, no
environment variables. Files are quoted in the text; if some are missing, the form can name them, at most twice.

**Why.** These programs need the network and a login at the same time. An agent with tools there could be told by a
file in the repository to send things away, or could read its own login: inside the read-only sandbox of Codex a shell
can see `~/.codex`. Without tools there is nothing to abuse.

**Gemini.** Its program, Antigravity (`agy`), was left out at first, because it keeps its login in the desktop's
keyring, and whoever can open that can open every password in it. But without a connection to the desktop it keeps the
login in a file (tested on 2026-12-29 with version 1.6.5; its log says so, its documentation does not). So the person
also logs in inside the box, and the keyring is never within reach. `agy` has no switch that takes the tools away. It
gets an agent definition without tools, and without that file it refuses to start. Rules that forbid each kind of tool
are only a second layer, because it accepts misspelled ones without a word. It cannot be told to forget a conversation either, so the office deletes everything but the login
after each call. AI credits, which cost extra, are switched off in each call.

The first two real answers on 2026-12-29, from Neon and Helium, were right, but not accepted, because `agy` listed
60 tools. Its documentation calls that list "names of all available tools" and does not say whether the agent can use
them. Signs that it cannot: the first request had 819 tokens, far too few to describe 60 tools, and the model could not
even call the tool with which it should hand in its answer. That is no proof, but the owner decided on the same day that
it is enough. So for Gemini the list does not count, only what was used: one step with a tool, another agent than ours
or another mode than "strict", and the answer is thrown away and Gemini paused. One narrow fail-closed exception is
allowed for `agy`'s hardcoded read-only `manage_task` built-in when `tool_name` and `tool_info.name` are both
`manage_task`, `parameters` is strictly `{"Action": "list"}`, `subagent_info` is absent, and `output` is absent or
`"No background tasks are currently running."`; every other tool or near-miss still pauses the provider. This notices a
tool afterwards; before that stand the agent without tools, the rules that forbid each kind, and the box, which shows
no files of the person.
The third answer, again from Neon, was accepted: a correct review in 16 seconds with one request and no tool.

**A login of its own.** The office logs in once for itself with each (`ai-council login claude`) and keeps that in
`state/logins/`. The person's `~/.claude` and `~/.codex` hold histories, settings and logs of all projects, so they are
not shown. Showing only the file with the login does not work: both programs save a renewed login as a new file in place
of the old one (tested on 2026-12-29 with dummy logins), which fails for a single shared file, and then the old login
may not be valid any more. With two logins the office and the person also never renew the same one at the same moment.
Optional `antigravity-3p` (`allowance_prefix = "3p"`) shares `state/logins/antigravity/` with `antigravity`
(`allowance_prefix = "gemini"`) under a per-program lock so the two never mutate the same login directory concurrently
while keeping their quota buckets separate.

**How it is kept.** After each call the office looks at what the program reported. If it offered or used any tool (Gemini: used), or
does not say clearly which it offered, the answer is thrown away and the provider is paused until a person resumes it;
also if the call broke off. File quotes never follow links, never show files that can hold secrets, and cannot be ended
by their content. Requested files are quoted up to a 300 KB budget (project files before references and skills); if the
budget is already full the follow-up asks for a final answer immediately, and answers flattened at top level are
accepted only when no raw `need_files` request remains. An answer cannot give a task more than the person allowed: plans with wider paths are sent back, only
the person can name files that decide how tests run, and risk can only go up. No prompt contains a key: keys are cut out
of changes, output, messages and file names before anything is shortened, and once more from the whole text right before
it is sent. Of a change, whole files decide, before and after it: a file that holds a key anywhere, or is no text, is
left out and named, because the middle of a private key does not look like one. A risky change that a premium reviewer
cannot see completely, with everything that belongs to it, waits for a person. As soon as one task of a job may not
leave this computer or FHNW, whatever its kind and state, no premium agent is asked about any of its tasks. This is
checked before every single call.

**Costs.** Only the subscriptions are meant to be used, and no API key reaches the programs. Before each call Codex and
Antigravity have to say how much is left, and Claude that its login is a subscription; without a clear answer there is
no call, and at 95 % of an allowance neither. One gap remains: Claude says how much is left only in answers. If what is
known is old, one call can go beyond the limit, and costs extra if the person has allowed extra usage in the account.
Its answer is not taken, and nothing more is sent until the limit is reset, or if Claude does not say when that is,
until a person resumes it. The budget of the task (requests, tokens) holds for these calls as well. Each subscription
runs one turn at a time and stops once any reported quota window reaches `max_usage` (default 90%, hard cap 95%), with
an optional `max_per_day` turn cap if desired.

**Consequence.** Premium agents cannot run anything or explore on their own, so what they claim is never "observed". The
work that needs hands stays with the juniors. If no premium agent may see a project, a junior explorer plans, and risky
changes wait for a person.
