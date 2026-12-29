## Guided Tours (Isolated Examples)

These ten guided tours help a new user or agent walk through Hodei Boards using isolated example data without touching the active project.

### Example Isolation Contract

Every tour runs inside an explicit example space:

- **Marker:** `is_example: true`
- **Actor:** shown on every step (for example `example-guide` or `example-agent`)
- **Project:** isolated example project key (for example `example-hod`), never the active project root
- **Effects:** declared per step (`read-only`, `write`, or `destructive`)

Example material is loaded lazily when a tour is opened. Exiting or resetting the example space discards only example state and never modifies or deletes the active project.

### From Instructions to Capabilities

Every step below points to a real capability ID in the versioned catalog (`capabilities::discover` / `capabilities::describe`). Opening a step from `instructions.get` (`backlog instructions guided-tours` or MCP `get_backlog_instructions`) resolves to the exact same capability handle (`cli`, `mcp`, `webmcp`).

### Denied Actions and Alternatives

If the current actor or profile cannot run a step (for example a `read`-only actor or a `hosted` profile), the capability is reported as `denied` with a clear explanation and an available alternative (such as `task.view`, `decision.view`, `evidence.list`, `change.view`, or `instructions.get`). Unknown or off-surface capabilities are reported separately as `absent`.

### The Ten Guided Tours

1. **`coordinate-three-projects`** — Coordinate three projects across task scopes (`task.list`, `task.view`, `task.explain`).
2. **`question-to-decision`** — Answer and document: ask a question (`task.ask`), record the answer (`task.answer`), promote it to a decision (`task.promote-answer`), and review the resulting decision (`decision.view`).
3. **`team-manual`** — Create a team manual (`doc.create`), read it back (`doc.view`), and verify search discovery (`doc.search`).
4. **`delegate-work`** — Delegate work (`task.list`, `context.capsule`, `evidence.add`, `task.claim`, `task.release`).
5. **`test-a-tool`** — Test a tool safely in the example space (`task.create`, `task.view`, `task.search`).
6. **`resolve-conflict`** — Resolve a conflict (`task.edit`, `change.view`, `task.view`).
7. **`plan-delivery`** — Plan a delivery (`milestone.add`, `task.create`, `task.explain`, `milestone.list`).
8. **`recover-disconnect`** — Recover after disconnect (`sync.run`, `change.view`, `task.list`).
9. **`agent-to-receipt`** — Follow an execution: claim work as an agent (`task.claim`), attach execution evidence (`evidence.add`), accept it (`evidence.accept`), inspect the evidence log (`evidence.list`), and verify the change receipt (`change.view`).
10. **`discover-and-safeguard`** — Read instructions (`instructions.get`), inspect a task (`task.view`), and list decisions (`decision.list`) while confirming denied mutations explain their reason and alternative.
