# Orchestration

- A member owns a kind of work; it is not a stage every task passes. Most tasks need one member.
- Do not create a followup for something you can do well in this run. One finished, verified result beats several partial hand-offs.
- Delegate pieces that are independent. Each followup stands alone: goal, context, how to check it.
- If your CLI has subagents, use them inside a run when a second view or parallel work changes the outcome.
- Do not sleep or poll for something slow: `finish` with `waiting`.

## Ending a run
Every run ends with the `finish` tool. A summary says what was done, what was verified and what was assumed.

| status | when | give |
|---|---|---|
| `done` | the task is complete | `summary` |
| `needs_decision` | only the owner can settle it | `question`, `options`, `recommendation` |
| `delegated` | subtasks go first, then you go on | `followups` |
| `waiting` | a time, CI or a person | `wait`: `reason`, `on`, `until` or `check` |
| `failed` | it cannot be done | `summary`: what you tried and what is in the way |

Put anything worth remembering next time in `lessons`, one line each; use `add_note` for knowledge about a project's code.
