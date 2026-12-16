#!/usr/bin/env node

import { runLint } from '../../tools/host/run-lint.mjs'
import { runHostCli } from '../../tools/host/operation-effect.mjs'

const code = await runHostCli((signal) => runLint({ signal }))
if (code) process.exitCode = code
