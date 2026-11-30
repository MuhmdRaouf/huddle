---
description: DeepSeek models: list them, pick which appear in /model
argument-hint: '[add|remove|set <model id>...]'
allowed-tools: Bash(sh:*), AskUserQuestion
---

!`sh "${CLAUDE_PLUGIN_ROOT}/dist/run" provider deepseek models $ARGUMENTS 2>&1`

Show the report above to the user as it is, without reformatting.
The list holds the models huddle knows by name that the provider lists, plus any already picked or in /model.

When the command had an argument (`add`, `remove` or `set`), the report is the result: stop there.

With no argument, the user picks in the dialog:

1. Run `sh "${CLAUDE_PLUGIN_ROOT}/dist/run" provider deepseek models --json`. It prints the shown models as one JSON array of rows with `id`, `name`, `picked`, `written` and `price` (`input` and `output` in USD per 1M tokens, or null).
2. Ask with the AskUserQuestion tool, multiSelect: true, question "Which DeepSeek models should be in /model?", header "Models". One option per row, in list order: label is the row's `name`; description is its `id`, then "picked" or "not picked", then its price from `input` and `output`, written like "$1.4 in / $4.4 out per 1M", or "no price". A question takes at most 4 options and at least 2: with more than 4 rows, split them in list order over the fewest questions of 2 to 4 options each, numbered in the question (" (1 of 2)") and the header ("Models 1"); one call takes at most 4 questions, so ask again for the rest. With a single row, add the option "None" beside it.
3. Collect the ids of every chosen row across the questions. If the user cancels the dialog or picks nothing, change nothing and say so in one line: "No change: /model keeps its DeepSeek models." Never run `set` with an empty list from the dialog.
4. Run `sh "${CLAUDE_PLUGIN_ROOT}/dist/run" provider deepseek models set <the chosen ids>` and show its output as it is.

Use only ids from the list, exactly as the JSON gives them. Do nothing else.

In a terminal, `huddle provider deepseek models` is a checkbox list: up/down or j/k move, space ticks, enter saves, esc or q leaves. `huddle provider deepseek models --open` also opens the dashboard's tick list in the browser.
