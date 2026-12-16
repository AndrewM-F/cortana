#!/usr/bin/env node
import { verifyMlxHandshake } from '../../tools/host/mlx-handshake.mjs'
import { runHostCli } from '../../tools/host/operation-effect.mjs'

const [executable, ...extra] = process.argv.slice(2)
if (!executable || extra.length) throw new Error('usage: verify-mlx-handshake.mjs <executable>')
await runHostCli((signal) => verifyMlxHandshake(executable, signal))
