#!/usr/bin/env node
import { verifyMlxHandshake } from '../../tools/host/mlx-handshake.ts'
import { runHostCli } from '../../tools/host/operation-effect.ts'

const [executable, ...extra] = process.argv.slice(2)
if (!executable || extra.length) throw new Error('usage: verify-mlx-handshake.ts <executable>')
await runHostCli((signal) => verifyMlxHandshake(executable, signal))
