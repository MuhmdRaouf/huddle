---
description: "Set MiniMax up: key, huddle-router lane, MiniMax in /model"
disable-model-invocation: true
allowed-tools: Bash(sh:*)
---

!`sh "${CLAUDE_PLUGIN_ROOT}/dist/run" provider minimax setup`

Show the report above to the user as it is. If it prints a key page link, tell the user to paste the key there: setup finishes by itself. If it names a missing key, repeat the command the report names; never ask for the key in the chat, and never read or print a key file. Exit 6 means not ready; the report names every check. Add nothing else.
