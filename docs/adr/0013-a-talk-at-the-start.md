# 13. Everything that only the person knows is asked at the start

Date: 2026-12-29. State: accepted.

**Decision.** `ai-council start` is the usual way to begin a job. It asks two things once per project and remembers the
answers: who may see the code, and what happens with the result. Then a model of Planet Express asks at most two
rounds of up to five questions, each with a suggestion that Enter accepts, and writes down the objective, the
specification, what may be changed, the checks and the criteria. The person confirms or corrects that. After it nobody
is asked, unless there is no other way (decision 12). `ai-council run` still takes everything as options.

**Why.** An office that works alone for hours cannot ask, so what is open has to come up before. A model finds the gaps
in a wish better than a form does, and Planet Express costs nothing. The model gets a short time to think, because
somebody waits: with "low" effort an outline took between half a minute and one, without it more than two.

**What the model sees.** A clone of the last commit: the names of the files and those that say what the project is, such
as the README and `Cargo.toml`, without secrets (`security/reading.rs`). It also learns which programs a check can
use in the sandbox, because a new project has to choose some.

**The result in the repository.** Until now only the command `deliver` put a branch there. The person can agree to that
in advance now. The office then does it when the job is finished, also after a restart: one new branch, nothing else is
changed, nothing is pushed. If a branch has that name already, the end of the job's id is added. If parts of the job are
missing, or the branch cannot be made, the person is told why and decides (`orchestrator/delivery.rs`).

**Consequence.** Whatever can be wrong, such as an unknown option, a folder that sandboxes may not see or a missing
login for GitHub, is checked before the talk, so that no answers are lost. If the model does not answer in between, the
answers so far are kept and Enter tries again.
