---
description: Show or switch whether huddle stores request text (off by default), or delete the stored text
argument-hint: 'on|off|forget'
disable-model-invocation: true
allowed-tools: Bash(sh:*)
---

!`sh "${CLAUDE_PLUGIN_ROOT}/dist/run" capture $ARGUMENTS 2>&1`

Show the output above to the user as it is. Do not summarize or condense it. Add nothing.
