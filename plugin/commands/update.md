---
description: Update the huddle binary to the latest published release
disable-model-invocation: true
allowed-tools: Bash(sh:*)
---

!`sh "${CLAUDE_PLUGIN_ROOT}/dist/run" update 2>&1`

Show the output above to the user as it is. Do nothing else.
