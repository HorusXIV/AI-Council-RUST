# 3. Sandboxes reach models only through a broker

**Decision.** (Extended by [decision 15](0015-downloading-dependencies.md): registries of packages.) A sandbox has no
network. Each attempt gets its own Unix socket to a broker in the orchestrator, which allows one operation (chat
completion) with the agent's model, enforces the budget of the task, and adds the API key.

**Why.** Code written by a model must not be able to read the key or send data elsewhere. Limits, pausing and the kill
switch then also apply to every single request, whatever the agent program does.

**Consequence.** Only for Planet Express. Premium subscriptions are used through their own unmodified programs; their
credentials are never read or passed on.
