#!/usr/bin/env node

import { runLint } from '../../tools/host/run-lint.mjs'

const code = await runLint()
if (code) process.exit(code)
