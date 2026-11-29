---
description: DeepSeek models: list them, pick which appear in /model
argument-hint: '[add|remove|set <model id>...]'
allowed-tools: Bash(sh:*)
---

!`sh "${CLAUDE_PLUGIN_ROOT}/dist/run" provider deepseek models $ARGUMENTS 2>&1`

Show the report above to the user as it is, without reformatting. Add nothing else.
The same list can be ticked on the dashboard's Providers page.
In a terminal, `huddle provider deepseek models` is a checkbox list: up/down or j/k move, space ticks, enter saves, esc or q leaves.
