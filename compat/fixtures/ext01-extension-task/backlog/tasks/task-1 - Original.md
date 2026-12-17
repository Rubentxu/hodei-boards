---
id: TASK-1
title: Original
status: To Do
assignee: [@alex]
created_date: '2026-01-01'
labels: []
dependencies: []
# external approval
approval:
  origin:
    app: example-capture
  state: awaiting
  # Keep this comment and the written values.
  version: 1.10
  checks: [one, 'two']
  note: |
    title: text inside a value
    ---
hodei:
  schemaVersion: 1
  identity:
    account: 'acme'
    sourceId: 'home-repo'
    taskId: 'TASK-1'
    incarnation: 'inc-01'
  links:
    - relation: 'evidence'
      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-2'
      provenance: 'https://example.invalid/run/1'
      revision: 'sha256:abc123'
  planning:
    team: 'core'
    iteration: '2026-12'
reviewed: 2026-02-01
code: 007
ratio: 1.10
values: [one, 'two'] # keep flow style
external: &external {ratio: 1.10}
external_copy: *external
---

## Description

<!-- SECTION:DESCRIPTION:BEGIN -->
Original body
<!-- SECTION:DESCRIPTION:END -->

## Extra Notes

Keep this section.
