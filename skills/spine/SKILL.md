---
name: spine
description: >-
  Use when the user invokes /spine (or /spine:spine when installed as a
  plugin) or starts a new project or critical subsystem and wants to
  collaboratively elicit core invariants, freedoms, explicit state-machine
  boundaries, and an optional executable Quint specification through
  minimal concrete traces.
---

# Spine — Collaborative Spec Elicitation

The method and its command reference ship inside the `spine` binary, so the instructions always match the version that will run them. This file is only the entry point.

1. Run `spine skill show` and follow what it prints as this skill's instructions, with the user's request as its input.
2. When those instructions name a reference file (`references/<file>`), read it with `spine skill show references/<file>`. `spine skill list` lists them.

If `spine` is not on `PATH`, stop and tell the user to install it: <https://github.com/nfurfaro/spine-spec#install>. If `spine skill` is rejected as an invalid choice, the installed binary predates this skill: tell the user to rebuild it from a current checkout. Do not improvise the method from memory in either case.
