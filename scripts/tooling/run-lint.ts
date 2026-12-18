#!/usr/bin/env node

import { runLint } from '../../tools/host/run-lint.ts'
import { runHostCli } from '../../tools/host/operation-effect.ts'

const code = await runHostCli((signal) => runLint({ signal }))
if (code) process.exitCode = code
