# 1. One process, SQLite, and a tick that can be repeated

**Decision.** One orchestrator per installation (file lock). All state is in SQLite (WAL, `synchronous=FULL`). The loop
derives the next steps from the database; the CLI writes to the database and then wakes the loop through a socket.

**Why.** Work must survive crashes. If memory holds nothing that matters, recovery is the normal path: tasks of a dead
owner go back to `READY`, and a commit that is already merged is not made again. Scheduling costs no tokens.

**Consequence.** Work cannot be spread over several computers. That was not asked for.
