# 4. Waiting ends the turn, and two kinds of circles are refused

**Decision.** An agent that waits ends its process. Questions are answered in separate, short, read-only turns that can
neither wait nor ask nor delegate. Refused are circles in which tasks wait for each other's end, and circles in which
agents wait for each other's answers.

**Why.** Because of the separate turns, a circle of questions is not a real deadlock, but it wastes two waits; the second
agent is told to answer first. A task that waits for its child, while the child asks its author something, is allowed.

**Consequence.** Every wait also has a time limit, after which the agent continues without an answer. The first answer
to a question is free; answers to answers count, so that no conversation can go on forever.
