---
description: Set huddle up, or show whether one coding CLI is ready
argument-hint: "[harness]"
disable-model-invocation: true
allowed-tools: Bash(sh:*)
---

!`sh "${CLAUDE_PLUGIN_ROOT}/dist/run" setup --install 2>&1`
!`sh "${CLAUDE_PLUGIN_ROOT}/dist/run" setup $ARGUMENTS 2>&1`

The router, `huddle run` and the MCP server find each harness in your login shell's `PATH` first, then the
terminal's, skipping the `~/.paradev/bin`, `~/.paradev-*/bin` and `~/.superset*/bin` wrapper folders.

Show the output above to the user as it is. If it says to restart Claude Code, tell the user to restart it
once. Do nothing else.
