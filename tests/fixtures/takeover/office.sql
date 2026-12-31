PRAGMA user_version = 7;
PRAGMA foreign_keys = OFF;
BEGIN TRANSACTION;
CREATE TABLE allowances (
  provider TEXT NOT NULL, name TEXT NOT NULL, used REAL NOT NULL, resets_at REAL, updated_at REAL NOT NULL,
  PRIMARY KEY (provider, name)
) STRICT;
INSERT INTO "allowances" VALUES('codex','5 hours',0.25,4102444800.0,1797768000.0);
INSERT INTO "allowances" VALUES('codex','7 days',0.6,4102444800.0,1797768000.0);
INSERT INTO "allowances" VALUES('claude','5 hours',0.1,4102444800.0,1797768000.0);
INSERT INTO "allowances" VALUES('antigravity','daily',0.4,4102444800.0,1797768000.0);
CREATE TABLE answers (
  seq INTEGER PRIMARY KEY AUTOINCREMENT, at REAL NOT NULL, provider TEXT NOT NULL, attempt_id TEXT NOT NULL,
  seconds REAL NOT NULL, first_token REAL NOT NULL, speed REAL,
  in_flight INTEGER NOT NULL, input_tokens INTEGER NOT NULL, output_tokens INTEGER NOT NULL
) STRICT;
CREATE TABLE attempts (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id), number INTEGER NOT NULL,
  agent_id TEXT NOT NULL, provider TEXT NOT NULL, started_at REAL NOT NULL, ended_at REAL,
  outcome TEXT, detail TEXT NOT NULL DEFAULT '', requests INTEGER NOT NULL DEFAULT 0,
  input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0,
  UNIQUE (task_id, number)
) STRICT;
INSERT INTO "attempts" VALUES('a-fin-impl-1','t-fin-impl',1,'ada','planet-express',1797595320.0,1797595620.0,'ok','Implemented checklist validation',2,1500,420);
INSERT INTO "attempts" VALUES('a-fin-test-1','t-fin-test',1,'grace','planet-express',1797595860.0,1797595920.0,'error','Tests failed on empty input',1,800,120);
INSERT INTO "attempts" VALUES('a-fin-test-2','t-fin-test',2,'grace','planet-express',1797595980.0,1797596040.0,'ok','Added edge-case tests',1,900,200);
INSERT INTO "attempts" VALUES('a-fin-doc-1','t-fin-doc',1,'nora','planet-express',1797596220.0,1797596280.0,'ok','Wrote Markdown guide',1,600,180);
INSERT INTO "attempts" VALUES('a-act-running-1','t-act-running',1,'ben','planet-express',1797681720.0,NULL,NULL,'',0,0,0);
INSERT INTO "attempts" VALUES('a-act-help-1','t-act-help',1,'ada','planet-express',1797681840.0,1797682140.0,'error','Rounding mismatch in test',1,1100,300);
INSERT INTO "attempts" VALUES('a-act-quota-1','t-act-quota',1,'grace','planet-express',1797681960.0,1797682020.0,'quota','Provider quota reset later',1,200,50);
CREATE TABLE decisions (
  id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES jobs(id), task_id TEXT REFERENCES tasks(id),
  author TEXT NOT NULL, title TEXT NOT NULL, body TEXT NOT NULL, data_policy TEXT NOT NULL,
  supersedes TEXT REFERENCES decisions(id), created_at REAL NOT NULL
) STRICT;
INSERT INTO "decisions" VALUES('d-fin-1','j-takeover-finished','t-fin-impl','vera','Checklist format','Keep the checklist as Markdown with one line per release step.','external_allowed',NULL,1797596500.0);
INSERT INTO "decisions" VALUES('d-act-1','j-takeover-active','t-act-ready','vera','CSV delimiter','Use semicolons because the target spreadsheet uses a German locale.','external_allowed',NULL,1797682200.0);
INSERT INTO "decisions" VALUES('d-act-2','j-takeover-active','t-act-ready','vera','CSV delimiter','Use commas to match RFC 4180; the spreadsheet imports it correctly.','external_allowed','d-act-1',1797682500.0);
CREATE TABLE events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT, at REAL NOT NULL, kind TEXT NOT NULL, job_id TEXT, task_id TEXT,
  agent_id TEXT, data TEXT NOT NULL
) STRICT;
INSERT INTO "events" VALUES(1,1797595200.0,'job.created','j-takeover-finished',NULL,NULL,'{"objective": "Document the release checklist", "data_policy": "external_allowed"}');
INSERT INTO "events" VALUES(2,1797681600.0,'job.created','j-takeover-active',NULL,NULL,'{"objective": "Add CSV export to the report", "data_policy": "external_allowed"}');
INSERT INTO "events" VALUES(3,1797595260.0,'task.created','j-takeover-finished','t-fin-impl',NULL,'{"objective": "Implement release checklist command"}');
INSERT INTO "events" VALUES(4,1797595260.0,'task.state','j-takeover-finished','t-fin-impl','ada','{"old": "PENDING", "new": "READY", "reason": ""}');
INSERT INTO "events" VALUES(5,1797595320.0,'task.state','j-takeover-finished','t-fin-impl','ada','{"old": "READY", "new": "RUNNING", "reason": ""}');
INSERT INTO "events" VALUES(6,1797595625.0,'task.state','j-takeover-finished','t-fin-impl','ada','{"old": "RUNNING", "new": "VALIDATING", "reason": ""}');
INSERT INTO "events" VALUES(7,1797595640.0,'task.state','j-takeover-finished','t-fin-impl','ada','{"old": "VALIDATING", "new": "COMPLETED", "reason": "validated cleanly"}');
INSERT INTO "events" VALUES(8,1797595800.0,'task.created','j-takeover-finished','t-fin-test',NULL,'{"objective": "Test checklist edge cases"}');
INSERT INTO "events" VALUES(9,1797595800.0,'task.state','j-takeover-finished','t-fin-test','grace','{"old": "PENDING", "new": "READY", "reason": ""}');
INSERT INTO "events" VALUES(10,1797595860.0,'task.state','j-takeover-finished','t-fin-test','grace','{"old": "READY", "new": "RUNNING", "reason": ""}');
INSERT INTO "events" VALUES(11,1797595925.0,'task.state','j-takeover-finished','t-fin-test','grace','{"old": "RUNNING", "new": "READY", "reason": "validation failed"}');
INSERT INTO "events" VALUES(12,1797595980.0,'task.state','j-takeover-finished','t-fin-test','grace','{"old": "READY", "new": "RUNNING", "reason": ""}');
INSERT INTO "events" VALUES(13,1797596045.0,'task.state','j-takeover-finished','t-fin-test','grace','{"old": "RUNNING", "new": "VALIDATING", "reason": ""}');
INSERT INTO "events" VALUES(14,1797596060.0,'task.state','j-takeover-finished','t-fin-test','grace','{"old": "VALIDATING", "new": "COMPLETED", "reason": "4 passed after edge-case test"}');
INSERT INTO "events" VALUES(15,1797596160.0,'task.created','j-takeover-finished','t-fin-doc',NULL,'{"objective": "Write release checklist guide"}');
INSERT INTO "events" VALUES(16,1797596160.0,'task.state','j-takeover-finished','t-fin-doc','nora','{"old": "PENDING", "new": "READY", "reason": ""}');
INSERT INTO "events" VALUES(17,1797596220.0,'task.state','j-takeover-finished','t-fin-doc','nora','{"old": "READY", "new": "RUNNING", "reason": ""}');
INSERT INTO "events" VALUES(18,1797596285.0,'task.state','j-takeover-finished','t-fin-doc','nora','{"old": "RUNNING", "new": "VALIDATING", "reason": ""}');
INSERT INTO "events" VALUES(19,1797596300.0,'task.state','j-takeover-finished','t-fin-doc','nora','{"old": "VALIDATING", "new": "COMPLETED", "reason": "documented"}');
INSERT INTO "events" VALUES(20,1797596700.0,'job.state','j-takeover-finished',NULL,NULL,'{"state": "FINISHED"}');
INSERT INTO "events" VALUES(21,1797681720.0,'task.created','j-takeover-active','t-act-ready',NULL,'{"objective": "Add CSV exporter module"}');
INSERT INTO "events" VALUES(22,1797681720.0,'task.state','j-takeover-active','t-act-ready',NULL,'{"old": "PENDING", "new": "READY", "reason": ""}');
INSERT INTO "events" VALUES(23,1797681660.0,'task.created','j-takeover-active','t-act-running',NULL,'{"objective": "Wire export button into CLI"}');
INSERT INTO "events" VALUES(24,1797681660.0,'task.state','j-takeover-active','t-act-running','ben','{"old": "PENDING", "new": "READY", "reason": ""}');
INSERT INTO "events" VALUES(25,1797681720.0,'task.state','j-takeover-active','t-act-running','ben','{"old": "READY", "new": "RUNNING", "reason": "wiring the CLI flag"}');
INSERT INTO "events" VALUES(26,1797681780.0,'task.created','j-takeover-active','t-act-help',NULL,'{"objective": "Repair currency rounding in export"}');
INSERT INTO "events" VALUES(27,1797681780.0,'task.state','j-takeover-active','t-act-help','ada','{"old": "PENDING", "new": "READY", "reason": ""}');
INSERT INTO "events" VALUES(28,1797681840.0,'task.state','j-takeover-active','t-act-help','ada','{"old": "READY", "new": "RUNNING", "reason": ""}');
INSERT INTO "events" VALUES(29,1797682160.0,'task.state','j-takeover-active','t-act-help','ada','{"old": "RUNNING", "new": "NEEDS_HELP", "reason": "Tests failed: rounding rule for CHF amounts needs a decision"}');
INSERT INTO "events" VALUES(30,1797681900.0,'task.created','j-takeover-active','t-act-quota',NULL,'{"objective": "Test CSV export against fixtures"}');
INSERT INTO "events" VALUES(31,1797681900.0,'task.state','j-takeover-active','t-act-quota','grace','{"old": "PENDING", "new": "READY", "reason": ""}');
INSERT INTO "events" VALUES(32,1797681960.0,'task.state','j-takeover-active','t-act-quota','grace','{"old": "READY", "new": "RUNNING", "reason": ""}');
INSERT INTO "events" VALUES(33,1797682030.0,'task.state','j-takeover-active','t-act-quota','grace','{"old": "RUNNING", "new": "WAITING_QUOTA", "reason": "provider quota exhausted until reset"}');
INSERT INTO "events" VALUES(34,1797682100.0,'task.advice','j-takeover-active','t-act-help','emil','{"text": "Senior advice: use banker''s rounding to two decimals"}');
INSERT INTO "events" VALUES(35,1797596500.0,'decision.recorded','j-takeover-finished','t-fin-impl','vera','{"id": "d-fin-1", "title": "Checklist format", "data_policy": "external_allowed"}');
INSERT INTO "events" VALUES(36,1797682200.0,'decision.recorded','j-takeover-active','t-act-ready','vera','{"id": "d-act-1", "title": "CSV delimiter", "data_policy": "external_allowed"}');
INSERT INTO "events" VALUES(37,1797682500.0,'decision.recorded','j-takeover-active','t-act-ready','vera','{"id": "d-act-2", "title": "CSV delimiter", "data_policy": "external_allowed"}');
INSERT INTO "events" VALUES(38,1797596100.0,'message.sent','j-takeover-finished','t-fin-test','grace','{"id": "m-fin-1", "recipient": "nora", "type": "handoff"}');
INSERT INTO "events" VALUES(39,1797682300.0,'message.sent','j-takeover-active','t-act-help','ada','{"id": "m-act-q1", "recipient": "ben", "type": "question"}');
INSERT INTO "events" VALUES(40,1797682400.0,'message.sent','j-takeover-active','t-act-help','ben','{"id": "m-act-a1", "recipient": "ada", "type": "answer"}');
INSERT INTO "events" VALUES(41,1797682600.0,'message.sent','j-takeover-active','t-act-quota','grace','{"id": "m-act-h1", "recipient": "human", "type": "blocker"}');
INSERT INTO "events" VALUES(42,1797682700.0,'message.sent','j-takeover-active','t-act-quota','human','{"id": "m-act-h2", "recipient": "grace", "type": "answer"}');
CREATE TABLE flags (name TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at REAL NOT NULL) STRICT;
CREATE TABLE gauges (
  provider TEXT PRIMARY KEY, "limit" INTEGER NOT NULL, in_flight INTEGER NOT NULL, waiting INTEGER NOT NULL,
  speed REAL, normal_speed REAL, updated_at REAL NOT NULL
) STRICT;
CREATE TABLE jobs (
  id TEXT PRIMARY KEY, project TEXT NOT NULL, objective TEXT NOT NULL, mode TEXT NOT NULL,
  source_repo TEXT NOT NULL, base_commit TEXT NOT NULL DEFAULT '', data_policy TEXT NOT NULL,
  fhnw_eligible INTEGER NOT NULL, tools TEXT NOT NULL DEFAULT '[]', state TEXT NOT NULL,
  deadline REAL, created_at REAL NOT NULL
, github INTEGER NOT NULL DEFAULT 0, copilot INTEGER NOT NULL DEFAULT 0) STRICT;
INSERT INTO "jobs" VALUES('j-takeover-finished','takeover-app','Document the release checklist','automatic','__SOURCE_REPO__','5f13392a25a762a03ad8dd2c017f2b3d22491689','external_allowed',1,'[]','FINISHED',NULL,1797595200.0,0,0);
INSERT INTO "jobs" VALUES('j-takeover-active','takeover-app','Add CSV export to the report','automatic','__SOURCE_REPO__','5f13392a25a762a03ad8dd2c017f2b3d22491689','external_allowed',1,'[]','ACTIVE',NULL,1797681600.0,0,0);
CREATE TABLE messages (
  id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES jobs(id), task_id TEXT NOT NULL REFERENCES tasks(id),
  thread_id TEXT NOT NULL, reply_to TEXT REFERENCES messages(id), sender TEXT NOT NULL, recipient TEXT NOT NULL,
  type TEXT NOT NULL, body TEXT NOT NULL, evidence TEXT NOT NULL, refs TEXT NOT NULL, urgent INTEGER NOT NULL,
  data_policy TEXT NOT NULL, created_at REAL NOT NULL, read_at REAL, acked_at REAL, dedupe_key TEXT UNIQUE
) STRICT;
INSERT INTO "messages" VALUES('m-fin-1','j-takeover-finished','t-fin-test','m-fin-1',NULL,'grace','nora','handoff','Checklist command tests pass; please document the flags.','inferred','[]',0,'external_allowed',1797596100.0,1797596150.0,NULL,NULL);
INSERT INTO "messages" VALUES('m-act-q1','j-takeover-active','t-act-help','m-act-q1',NULL,'ada','ben','question','The export rounds half-cent amounts differently in the [test] fixture. Which rounding should I follow?','observed','["tests/test_export.py:42"]',1,'external_allowed',1797682300.0,NULL,NULL,NULL);
INSERT INTO "messages" VALUES('m-act-a1','j-takeover-active','t-act-help','m-act-q1','m-act-q1','ben','ada','answer','Use banker''s rounding; update the specification instead of the fixture.','inferred','[]',0,'external_allowed',1797682400.0,1797682410.0,NULL,NULL);
INSERT INTO "messages" VALUES('m-act-h1','j-takeover-active','t-act-quota','m-act-h1',NULL,'grace','human','blocker','Fixture CSV is missing; I cannot generate it without network access.','observed','["tests/data/transactions.csv:1"]',1,'external_allowed',1797682600.0,NULL,NULL,NULL);
INSERT INTO "messages" VALUES('m-act-h2','j-takeover-active','t-act-quota','m-act-h1','m-act-h1','human','grace','answer','Generate it from the sample transactions in docs/.','inferred','[]',0,'external_allowed',1797682700.0,NULL,NULL,NULL);
CREATE TABLE providers (
  name TEXT PRIMARY KEY, paused INTEGER NOT NULL DEFAULT 0, down_until REAL NOT NULL DEFAULT 0,
  failures INTEGER NOT NULL DEFAULT 0, reset_known INTEGER NOT NULL DEFAULT 0,
  detail TEXT NOT NULL DEFAULT '', updated_at REAL NOT NULL
) STRICT;
INSERT INTO "providers" VALUES('codex',1,0.0,5,0,'quota exhausted until Monday',1797768000.0);
INSERT INTO "providers" VALUES('antigravity',0,4102444800.0,0,1,'rate limit window',1797768000.0);
CREATE TABLE pull_requests (
  job_id TEXT PRIMARY KEY REFERENCES jobs(id), repository TEXT NOT NULL, base TEXT NOT NULL,
  branch TEXT NOT NULL, head TEXT NOT NULL, number INTEGER, url TEXT NOT NULL, title TEXT NOT NULL,
  state TEXT NOT NULL, note TEXT NOT NULL, since REAL NOT NULL, next_look REAL NOT NULL, failures INTEGER NOT NULL,
  task_id TEXT REFERENCES tasks(id), asked REAL NOT NULL, review TEXT NOT NULL, judged TEXT NOT NULL,
  rounds INTEGER NOT NULL, again INTEGER NOT NULL
) STRICT;
INSERT INTO "pull_requests" VALUES('j-takeover-active','example/takeover-app','main','feat/add-csv-export','4b5f14fb227099f8f045c26d07872671caf80070',42,'https://github.com/example/takeover-app/pull/42','Add CSV export to the report','person','Review the migration and merge it on GitHub',1797766200.0,1797768600.0,0,NULL,0.0,'','',0,0);
CREATE TABLE sessions (
  agent_id TEXT NOT NULL, task_id TEXT NOT NULL REFERENCES tasks(id), provider TEXT NOT NULL,
  session_id TEXT NOT NULL, updated_at REAL NOT NULL, PRIMARY KEY (agent_id, task_id)
) STRICT;
CREATE TABLE task_deps (
  task_id TEXT NOT NULL REFERENCES tasks(id), depends_on TEXT NOT NULL REFERENCES tasks(id),
  PRIMARY KEY (task_id, depends_on)
) STRICT;
CREATE TABLE tasks (
  id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES jobs(id), parent_id TEXT REFERENCES tasks(id),
  depth INTEGER NOT NULL DEFAULT 0, contract TEXT NOT NULL, state TEXT NOT NULL, reason TEXT NOT NULL DEFAULT '',
  priority INTEGER NOT NULL DEFAULT 0, agent_id TEXT, attempts INTEGER NOT NULL DEFAULT 0,
  interruptions INTEGER NOT NULL DEFAULT 0, not_before REAL NOT NULL DEFAULT 0,
  lease_owner TEXT, lease_expires REAL, "commit" TEXT, dedupe_key TEXT UNIQUE,
  created_at REAL NOT NULL, updated_at REAL NOT NULL
, spent_before INTEGER NOT NULL DEFAULT 0) STRICT;
INSERT INTO "tasks" VALUES('t-fin-impl','j-takeover-finished',NULL,0,'{"objective":"Implement release checklist command","specification":"Add format_steps to src/checklist.py and keep the output numbered.","kind":"implement","change":null,"role":"junior_developer","agent":null,"permitted_paths":["src/**"],"acceptance_paths":["tests/test_checklist.py"],"validation":[{"run":"python -m pytest -q","timeout":600,"must_match":"[1-9][0-9]* passed"}],"acceptance_criteria":["Number steps from one","Empty input returns an empty list"],"required_artifacts":[],"complexity":"low","risk":"low","data_policy":"external_allowed","deadline":null,"budget":{"max_attempts":3,"turn_timeout":1800,"max_tokens":null,"max_requests":null,"junior_messages":20,"premium_messages":3,"max_children":4}}','COMPLETED','validated cleanly',0,'ada',1,0,0.0,NULL,NULL,'4b5f14fb227099f8f045c26d07872671caf80070',NULL,1797595260.0,1797595640.0,0);
INSERT INTO "tasks" VALUES('t-fin-test','j-takeover-finished',NULL,0,'{"objective":"Test checklist edge cases","specification":"Cover an empty checklist and numbered output in tests/test_checklist.py.","kind":"test","change":null,"role":"junior_tester","agent":null,"permitted_paths":["tests/**"],"acceptance_paths":["tests/test_checklist.py"],"validation":[{"run":"python -m pytest -q","timeout":600,"must_match":"[1-9][0-9]* passed"}],"acceptance_criteria":["Empty checklist returns no entries","Two steps are numbered"],"required_artifacts":[],"complexity":"low","risk":"low","data_policy":"external_allowed","deadline":null,"budget":{"max_attempts":3,"turn_timeout":1800,"max_tokens":null,"max_requests":null,"junior_messages":20,"premium_messages":3,"max_children":4}}','COMPLETED','4 passed after edge-case test',0,'grace',2,0,0.0,NULL,NULL,'4b5f14fb227099f8f045c26d07872671caf80070',NULL,1797595800.0,1797596060.0,0);
INSERT INTO "tasks" VALUES('t-fin-doc','j-takeover-finished',NULL,0,'{"objective":"Write release checklist guide","specification":"Document the release steps in docs/release-checklist.md.","kind":"document","change":null,"role":"documentation_specialist","agent":null,"permitted_paths":["docs/**"],"acceptance_paths":["tests/test_checklist.py"],"validation":[{"run":"python -m pytest -q","timeout":600,"must_match":"[1-9][0-9]* passed"}],"acceptance_criteria":["Guide lists test, changelog and tag steps"],"required_artifacts":["docs/release-checklist.md"],"complexity":"low","risk":"low","data_policy":"external_allowed","deadline":null,"budget":{"max_attempts":3,"turn_timeout":1800,"max_tokens":null,"max_requests":null,"junior_messages":20,"premium_messages":3,"max_children":4}}','COMPLETED','documented',0,'nora',1,0,0.0,NULL,NULL,'4b5f14fb227099f8f045c26d07872671caf80070',NULL,1797596160.0,1797596300.0,0);
INSERT INTO "tasks" VALUES('t-act-ready','j-takeover-active',NULL,0,'{"objective":"Add CSV exporter module","specification":"Create src/export.py with an RFC 4180 writer and a delimiter option.","kind":"implement","change":null,"role":"junior_developer","agent":null,"permitted_paths":["src/**"],"acceptance_paths":["tests/test_export.py"],"validation":[{"run":"python -m pytest tests/test_export.py -q","timeout":600,"must_match":"[1-9][0-9]* passed"}],"acceptance_criteria":["Writes RFC 4180 rows","Supports a comma delimiter"],"required_artifacts":[],"complexity":"medium","risk":"medium","data_policy":"external_allowed","deadline":null,"budget":{"max_attempts":4,"turn_timeout":1800,"max_tokens":null,"max_requests":null,"junior_messages":20,"premium_messages":3,"max_children":4}}','READY','',10,NULL,0,0,0.0,NULL,NULL,NULL,NULL,1797681720.0,1797681720.0,0);
INSERT INTO "tasks" VALUES('t-act-running','j-takeover-active',NULL,0,'{"objective":"Wire export button into CLI","specification":"Add --csv to the report CLI and write the export to stdout.","kind":"implement","change":null,"role":"junior_developer","agent":null,"permitted_paths":["src/**"],"acceptance_paths":["tests/test_export.py"],"validation":[{"run":"python -m pytest tests/test_cli_export.py -q","timeout":600,"must_match":null}],"acceptance_criteria":["CLI accepts --csv","Writes to stdout"],"required_artifacts":[],"complexity":"medium","risk":"medium","data_policy":"external_allowed","deadline":null,"budget":{"max_attempts":3,"turn_timeout":1800,"max_tokens":null,"max_requests":null,"junior_messages":20,"premium_messages":3,"max_children":4}}','RUNNING','wiring the CLI flag',5,'ben',1,0,0.0,'old-office-owner',1797764400.0,NULL,NULL,1797681660.0,1797681720.0,0);
INSERT INTO "tasks" VALUES('t-act-help','j-takeover-active',NULL,0,'{"objective":"Repair currency rounding in export","specification":"Fix half-cent rounding for CHF amounts in src/export.py.","kind":"implement","change":null,"role":"junior_developer","agent":null,"permitted_paths":["src/**"],"acceptance_paths":["tests/test_export.py"],"validation":[{"run":"python -m pytest tests/test_export.py -q","timeout":600,"must_match":"[1-9][0-9]* passed"}],"acceptance_criteria":["CHF amounts use banker''s rounding"],"required_artifacts":[],"complexity":"medium","risk":"medium","data_policy":"external_allowed","deadline":null,"budget":{"max_attempts":3,"turn_timeout":1800,"max_tokens":null,"max_requests":null,"junior_messages":20,"premium_messages":3,"max_children":4}}','NEEDS_HELP','Tests failed: rounding rule for CHF amounts needs a decision',4,'ada',1,1,0.0,NULL,NULL,NULL,NULL,1797681780.0,1797682160.0,0);
INSERT INTO "tasks" VALUES('t-act-quota','j-takeover-active',NULL,0,'{"objective":"Test CSV export against fixtures","specification":"Add tests for quoted fields, embedded commas and empty values.","kind":"test","change":null,"role":"junior_tester","agent":null,"permitted_paths":["tests/**"],"acceptance_paths":["tests/test_export.py"],"validation":[{"run":"python -m pytest tests/test_export.py -q","timeout":600,"must_match":"[1-9][0-9]* passed"}],"acceptance_criteria":["Covers quoted fields and empty values"],"required_artifacts":[],"complexity":"medium","risk":"low","data_policy":"external_allowed","deadline":null,"budget":{"max_attempts":3,"turn_timeout":1800,"max_tokens":null,"max_requests":null,"junior_messages":20,"premium_messages":3,"max_children":4}}','WAITING_QUOTA','provider quota exhausted until reset',1,'grace',1,0,4102444800.0,NULL,NULL,NULL,NULL,1797681900.0,1797682030.0,0);
CREATE TABLE validations (
  id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id), attempt_id TEXT NOT NULL,
  passed INTEGER NOT NULL, fingerprint TEXT NOT NULL, report TEXT NOT NULL, created_at REAL NOT NULL
) STRICT;
INSERT INTO "validations" VALUES('v-fin-impl-1','t-fin-impl','a-fin-impl-1',1,'fp-fin-impl-pass','{"passed":true,"commit":"4b5f14fb227099f8f045c26d07872671caf80070","violations":[],"commands":[{"run":"python -m pytest -q","exit_code":0,"passed":true,"seconds":1.25,"output_tail":"3 passed in 1.25s"}],"changed_paths":["src/checklist.py"],"needs_review":false,"fingerprint":"fp-fin-impl-pass","patch_path":null}',1797595630.0);
INSERT INTO "validations" VALUES('v-fin-test-1','t-fin-test','a-fin-test-1',0,'fp-fin-test-fail','{"passed":false,"commit":"4b5f14fb227099f8f045c26d07872671caf80070","violations":[],"commands":[{"run":"python -m pytest -q","exit_code":1,"passed":false,"seconds":0.8,"output_tail":"1 failed, 2 passed in 0.80s\nAssertionError: empty checklist should fail"}],"changed_paths":["tests/test_checklist.py"],"needs_review":false,"fingerprint":"fp-fin-test-fail","patch_path":null}',1797595930.0);
INSERT INTO "validations" VALUES('v-fin-test-2','t-fin-test','a-fin-test-2',1,'fp-fin-test-pass','{"passed":true,"commit":"4b5f14fb227099f8f045c26d07872671caf80070","violations":[],"commands":[{"run":"python -m pytest -q","exit_code":0,"passed":true,"seconds":0.91,"output_tail":"4 passed in 0.91s"}],"changed_paths":["tests/test_checklist.py"],"needs_review":false,"fingerprint":"fp-fin-test-pass","patch_path":null}',1797596050.0);
INSERT INTO "validations" VALUES('v-fin-doc-1','t-fin-doc','a-fin-doc-1',1,'fp-fin-doc-pass','{"passed":true,"commit":"4b5f14fb227099f8f045c26d07872671caf80070","violations":[],"commands":[{"run":"python -m pytest -q","exit_code":0,"passed":true,"seconds":0.9,"output_tail":"4 passed in 0.90s"}],"changed_paths":["docs/release-checklist.md"],"needs_review":false,"fingerprint":"fp-fin-doc-pass","patch_path":null}',1797596290.0);
INSERT INTO "validations" VALUES('v-act-help-1','t-act-help','a-act-help-1',0,'fp-act-help-fail','{"passed":false,"commit":null,"violations":[],"commands":[{"run":"python -m pytest tests/test_export.py -q","exit_code":1,"passed":false,"seconds":1.1,"output_tail":"1 failed, 3 passed in 1.10s\nAssertionError: 12.345 did not round to 12.35"}],"changed_paths":["src/export.py"],"needs_review":false,"fingerprint":"fp-act-help-fail","patch_path":null}',1797682150.0);
CREATE TABLE waits (
  task_id TEXT PRIMARY KEY REFERENCES tasks(id), agent_id TEXT NOT NULL,
  on_agent TEXT, message_id TEXT REFERENCES messages(id), on_task TEXT REFERENCES tasks(id),
  created_at REAL NOT NULL, expires_at REAL NOT NULL,
  CHECK ((on_agent IS NOT NULL AND message_id IS NOT NULL) <> (on_task IS NOT NULL))
) STRICT;
CREATE INDEX tasks_state ON tasks(state, priority DESC, created_at);
CREATE INDEX tasks_job ON tasks(job_id);
CREATE INDEX messages_inbox ON messages(recipient, read_at);
CREATE INDEX messages_task ON messages(task_id, created_at);
CREATE INDEX events_job ON events(job_id, seq);
CREATE INDEX answers_at ON answers(at);
CREATE INDEX answers_attempt ON answers(attempt_id);
DELETE FROM "sqlite_sequence";
INSERT INTO "sqlite_sequence" VALUES('events',42);
COMMIT;
